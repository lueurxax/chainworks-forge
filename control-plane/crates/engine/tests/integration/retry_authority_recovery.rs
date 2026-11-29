/// Retrying a stage must settle the old execution as Skipped and produce a new
/// execution for the same stage_id with attempt_number incremented by 1.
#[tokio::test]
async fn p091_startup_orphan_repair_enforce_settles_retry_with_recovered_authority() {
    let _env_lock = P091_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();

    let orphan_id = StageExecutionId::new();
    let sibling_id = StageExecutionId::new();
    let mut orphan = make_stage(orphan_id, run_id, StageStatus::Pending);
    orphan.attempt_number = 2;
    orphan.started_at = Utc::now();
    let mut sibling = make_stage(sibling_id, run_id, StageStatus::Completed);
    sibling.attempt_number = 3;
    sibling.started_at = orphan.started_at + chrono::Duration::seconds(1);
    sibling.completed_at = Some(sibling.started_at);
    sibling.settlement_kind = Some(domain::stage::StageSettlementKind::Completed);
    stages::insert(&pool, &orphan).await.unwrap();
    stages::insert(&pool, &sibling).await.unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let row = sqlx::query(
        "SELECT status, settlement_kind, terminal_reason FROM stage_executions WHERE id = ?",
    )
    .bind(orphan_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "skipped");
    assert_eq!(row.get::<String, _>("settlement_kind"), "skipped");
    assert_eq!(
        row.get::<String, _>("terminal_reason"),
        "stale_retry_recovered"
    );

    let authority = retry_stage_execution_authorities::find_by_id(
        &pool,
        &format!("p091-recovered-orphan:{orphan_id}"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(authority.authority_state.to_string(), "recovered_orphan");
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("stale_retry_recovered")
    );
    let work = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        work.iter()
            .all(|item| item.kind != db::work_item::WorkItemKind::AdvanceRun),
        "generic startup_catchup must not resurrect a run solely because of the pre-repair orphan"
    );
}

#[tokio::test]
async fn targeted_blocked_review_synthesis_reuses_retry_stage() {
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    std::fs::create_dir_all(&implementation_dir).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let frozen =
        workflow::compiler::compile(&test_workflow_yaml_path(), &test_agent_catalog_yaml_path())
            .unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    run.workflow_snapshot_json = Some(frozen.workflow_snapshot_json);
    run.catalog_snapshot_json = Some(frozen.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let retry_stage_id = StageExecutionId::new();
    let mut retry_stage = make_stage(retry_stage_id, run_id, StageStatus::Pending);
    retry_stage.stage_id = "state_9_implementation_reviewed".into();
    retry_stage.label = "Implementation reviewed against proposal".into();
    retry_stage.iteration = 40;
    retry_stage.attempt_number = 15;
    retry_stage.retry_reason = Some("operator_retry".into());
    stages::insert(&pool, &retry_stage).await.unwrap();

    retry_stage_execution_authorities::create_active(
        &pool,
        &RetryStageExecutionAuthority {
            id: format!("p091-retry-authority:{retry_stage_id}"),
            run_id,
            stage_id: "state_9_implementation_reviewed".into(),
            target_stage_execution_id: retry_stage_id,
            entry_kind: RetryAuthorityEntryKind::FullStageRetry,
            source_command_journal_id: Some("journal-targeted-review".into()),
            source_retry_work_item_id: Some(retry_stage_id.to_string()),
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

    let raw_path = implementation_dir.join("self-assessment.json");
    let self_assessment_raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": false,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": [],
        "tests_run": [],
        "docs_impacted": []
    });
    std::fs::write(
        &raw_path,
        serde_json::to_vec_pretty(&self_assessment_raw).unwrap(),
    )
    .unwrap();
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_10_implementation_refined".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: raw_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let summary = parse_implementation_self_assessment_v2(
        &self_assessment_raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &summary,
        artifact.created_at,
    )
    .await
    .unwrap();

    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(16),
        WorkQueue::new(pool.clone()),
    );
    let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id.to_string(),
        "stage_id": "state_9_implementation_reviewed",
        "target_stage_execution_id": retry_stage_id.to_string(),
        "retry_authority_id": format!("p091-retry-authority:{retry_stage_id}"),
        "reason": "operator_full_stage_retry",
        "enqueue_reason": "retry_stage"
    }))
    .unwrap();
    orchestrator
        .advance_run_from_payload(&payload)
        .await
        .unwrap();

    let refreshed_retry = stages::find_by_id(&pool, retry_stage_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        refreshed_retry.status,
        StageStatus::Completed,
        "blocked review synthesis must settle the targeted retry stage itself"
    );
    let same_state_stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|stage| stage.stage_id == "state_9_implementation_reviewed")
        .collect();
    assert_eq!(
        same_state_stages.len(),
        1,
        "targeted blocked-review synthesis must not fork a sibling review stage"
    );
    let authority = retry_stage_execution_authorities::find_by_id(
        &pool,
        &format!("p091-retry-authority:{retry_stage_id}"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
}

async fn seed_p091_orphan_candidate(
    pool: &sqlx::SqlitePool,
    suffix: &str,
) -> (RunId, StageExecutionId) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(pool, &run).await.unwrap();
    let orphan_id = StageExecutionId::new();
    let sibling_id = StageExecutionId::new();
    let mut orphan = make_stage(orphan_id, run_id, StageStatus::Pending);
    orphan.attempt_number = 2;
    orphan.started_at = Utc::now();
    orphan.label = format!("Orphan {suffix}");
    let mut sibling = make_stage(sibling_id, run_id, StageStatus::Completed);
    sibling.attempt_number = 3;
    sibling.started_at = orphan.started_at + chrono::Duration::seconds(1);
    sibling.completed_at = Some(sibling.started_at);
    sibling.settlement_kind = Some(domain::stage::StageSettlementKind::Completed);
    stages::insert(pool, &orphan).await.unwrap();
    stages::insert(pool, &sibling).await.unwrap();
    (run_id, orphan_id)
}

fn make_p091_side_effect(run_id: RunId, stage_execution_id: StageExecutionId) -> SideEffect {
    let now = Utc::now();
    SideEffect {
        id: SideEffectId::new(),
        run_id,
        stage_execution_id,
        agent_execution_id: None,
        effect_kind: EffectKind::GitPush,
        target_key: format!("refs/heads/p091-{stage_execution_id}"),
        idempotency_key: format!("idem-p091-{stage_execution_id}"),
        idempotency_key_version: 1,
        request_fingerprint: format!("fp-p091-{stage_execution_id}"),
        request_fingerprint_version: 1,
        status: SideEffectStatus::Prepared,
        owner_instance_id: None,
        lease_acquired_at: None,
        lease_renewed_at: None,
        lease_expires_at: None,
        deadline_at: Some(now + chrono::Duration::seconds(120)),
        external_write_started_at: None,
        external_write_attempted: false,
        attempt_budget_remaining: 3,
        expected_evidence_json: None,
        observed_evidence_summary_json: None,
        evidence_root: None,
        last_error_kind: None,
        last_error: None,
        settlement_txn_id: None,
        created_at: now,
        updated_at: now,
    }
}

async fn p091_latest_repair_sample_reasons(pool: &sqlx::SqlitePool) -> Vec<String> {
    let rows = sqlx::query("SELECT bounded_samples_json FROM p091_orphan_repair_passes")
        .fetch_all(pool)
        .await
        .unwrap();
    rows.into_iter()
        .flat_map(|row| {
            let raw: Option<String> = row.get("bounded_samples_json");
            raw.and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok())
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default()
        })
        .filter_map(|sample| {
            sample
                .get("reason")
                .and_then(|reason| reason.as_str())
                .map(str::to_string)
        })
        .collect()
}

#[tokio::test]
async fn p091_startup_orphan_repair_preserves_legitimate_waits() {
    let _env_lock = P091_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;

    let (approval_run, approval_stage) = seed_p091_orphan_candidate(&pool, "approval").await;
    approvals::insert(
        &pool,
        &make_approval(approval_run, "stage_test", ApprovalDecision::Pending),
    )
    .await
    .unwrap();

    let (side_effect_run, side_effect_stage) =
        seed_p091_orphan_candidate(&pool, "side-effect").await;
    side_effects::insert(
        &pool,
        &make_p091_side_effect(side_effect_run, side_effect_stage),
    )
    .await
    .unwrap();

    let (cursor_run, cursor_stage) = seed_p091_orphan_candidate(&pool, "cursor").await;
    workflow_conflicts::upsert_transition_cursor(
        &pool,
        &WorkflowTransitionCursorRecord {
            schema_version: WorkflowTransitionCursorRecord::SCHEMA_VERSION.to_string(),
            run_id: cursor_run.to_string(),
            current_state_id: "stage_test".into(),
            cursor_status: "awaiting_conflict_resolution".into(),
            resume_policy: "await_conflict_resolution".into(),
            selected_transition_id: None,
            selected_next_state_id: None,
            conflict_id: Some("p091-cursor".into()),
            conflict_fingerprint: Some("sha256:p091-cursor".into()),
            candidate_transition_hash: Some("sha256:p091-candidates".into()),
            terminal_failure_reason: None,
            updated_at: Utc::now(),
        },
    )
    .await
    .unwrap();

    let (live_work_run, live_work_stage) = seed_p091_orphan_candidate(&pool, "live-work").await;
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "p091-live-invoke".into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": live_work_run.to_string(),
                "stage_id": "stage_test",
                "stage_execution_id": live_work_stage.to_string()
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Pending,
            run_id: Some(live_work_run),
            stage_id: Some("stage_test".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let (_retry_after_run, retry_after_stage) =
        seed_p091_orphan_candidate(&pool, "retry-after").await;
    let mut execution = make_agent_execution(retry_after_stage, AgentStatus::Failed);
    execution.completed_at = Some(Utc::now());
    let execution_id = execution.id;
    agent_executions::insert(&pool, &execution).await.unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(execution_id, Utc::now());
    facts.retry_after = Some(Utc::now() + chrono::Duration::minutes(5));
    facts.operator_action_hint = Some(OperatorActionHint::WaitUntilRetryAfter);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let (_snapshot_run, snapshot_stage) = seed_p091_orphan_candidate(&pool, "snapshot").await;
    sqlx::query(
        r#"UPDATE stage_executions
           SET recovery_snapshot_json = ?1
           WHERE id = ?2"#,
    )
    .bind(r#"{"recovery_action":"wait_until_retry_after"}"#)
    .bind(snapshot_stage.to_string())
    .execute(&pool)
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    for stage_id in [
        approval_stage,
        side_effect_stage,
        cursor_stage,
        live_work_stage,
        retry_after_stage,
        snapshot_stage,
    ] {
        let stage = stages::find_by_id(&pool, stage_id).await.unwrap().unwrap();
        assert_eq!(
            stage.status,
            StageStatus::Pending,
            "legitimate wait {stage_id} must not be repaired as stale"
        );
    }

    let reasons = p091_latest_repair_sample_reasons(&pool).await;
    for expected in [
        "pending_approval",
        "unresolved_side_effect",
        "transition_cursor_parked",
        "live_work_item",
        "retry_after_or_quota_wait",
        "recovery_snapshot_wait",
    ] {
        assert!(
            reasons.iter().any(|reason| reason == expected),
            "missing P091 exclusion reason {expected}; got {reasons:?}"
        );
    }
}

#[tokio::test]
async fn p091_startup_orphan_repair_terminalizes_stale_active_authority() {
    let _env_lock = P091_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;
    let (run_id, orphan_stage_id) = seed_p091_orphan_candidate(&pool, "active-authority").await;
    insert_p091_authority_row(
        &pool,
        "auth-stale-active",
        run_id,
        "stage_test",
        orphan_stage_id,
        "full_stage_retry",
        "active",
        None,
    )
    .await;

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let stage = stages::find_by_id(&pool, orphan_stage_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stage.status, StageStatus::Skipped);
    let terminal_reason: String =
        sqlx::query_scalar("SELECT terminal_reason FROM stage_executions WHERE id = ?1")
            .bind(orphan_stage_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(terminal_reason, "stale_retry_recovered");
    let authority = retry_stage_execution_authorities::find_by_id(&pool, "auth-stale-active")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("stale_retry_recovered_after_conflict_resolution")
    );
}

#[tokio::test]
async fn p091_startup_recovery_requeues_abandoned_targeted_advance_by_authority() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();
    let mut target = make_stage(target_id, run_id, StageStatus::Pending);
    target.attempt_number = 2;
    stages::insert(&pool, &target).await.unwrap();
    insert_p091_authority_row(
        &pool,
        "auth-requeue-targeted",
        run_id,
        "stage_test",
        target_id,
        "full_stage_retry",
        "active",
        None,
    )
    .await;
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "advance-targeted-running".into(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "schema_version": "advance_run_payload.v1",
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "target_stage_execution_id": target_id.to_string(),
                "retry_authority_id": "auth-requeue-targeted",
                "enqueue_reason": "abandoned_advance_requeue"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
            created_at: Utc::now(),
            scheduled_at: Utc::now(),
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let item = work_items::find_by_id(&pool, "advance-targeted-running")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, db::work_item::WorkItemStatus::Pending);
    assert_eq!(
        item.last_error.as_deref(),
        Some("startup_repair_abandoned_targeted_advance_run")
    );
}

#[tokio::test]
async fn auto_contract_retry_authority_gap_recovery_completes_valid_legacy_invoke() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let source_exec_id = AgentExecutionId::new();
    let retry_exec_id = AgentExecutionId::new();
    let work_item_id = format!("auto-contract-output-retry:{stage_id}:{source_exec_id}");

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.retry_reason = Some("auto_contract_output_retry:security_checker".into());
    stages::insert(&pool, &stage).await.unwrap();
    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, stage_execution_id, agent_id, provider, provider_family, model, status,
            started_at, completed_at, owner_kind, owner_id)
           VALUES (?1, ?2, 'security_checker', 'claude_acp', 'claude', 'sonnet',
                   'completed', ?3, ?4, 'stage_execution', ?2)"#,
    )
    .bind(retry_exec_id.to_string())
    .bind(stage_id.to_string())
    .bind(Utc::now().to_rfc3339())
    .bind(Utc::now().to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(retry_exec_id, Utc::now());
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "security_checker",
                "provider": "claude_acp",
                "p058_claimed": {
                    "agent_execution_id": retry_exec_id.to_string()
                },
                "targeted_retry": {
                    "reason": "auto_contract_output_retry",
                    "source_stage_execution_id": StageExecutionId::new().to_string(),
                    "source_agent_execution_id": source_exec_id.to_string(),
                    "source_work_item_id": "p058-invoke:source:0"
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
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
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let authority = retry_stage_execution_authorities::find_active_by_target(&pool, stage_id)
        .await
        .unwrap()
        .expect("recovery should create missing authority");
    assert_eq!(
        authority.source_invoke_work_item_id.as_deref(),
        Some(work_item_id.as_str())
    );
    assert_eq!(
        authority.source_agent_execution_id.as_deref(),
        Some(source_exec_id.to_string().as_str())
    );
    let item = work_items::find_by_id(&pool, &work_item_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, db::work_item::WorkItemStatus::Completed);
    let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
    assert_eq!(
        payload["retry_authority_id"],
        serde_json::json!(authority.id)
    );
    assert_eq!(
        payload.pointer("/targeted_retry/retry_authority_id"),
        Some(&serde_json::json!(authority.id.clone()))
    );

    let advance_id = format!("advance-after-invoke:{work_item_id}");
    let advance = work_items::find_by_id(&pool, &advance_id)
        .await
        .unwrap()
        .expect("completion should enqueue targeted post-invoke advance");
    assert_eq!(advance.status, db::work_item::WorkItemStatus::Pending);
    let advance_payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
    assert_eq!(
        advance_payload["target_stage_execution_id"],
        serde_json::json!(stage_id.to_string())
    );
    assert_eq!(
        advance_payload["retry_authority_id"],
        serde_json::json!(authority.id)
    );
}

#[tokio::test]
async fn startup_recovery_completes_normal_invoke_blocked_by_stale_targeted_authority() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let authority_id = format!("p091-retry-authority:{stage_id}");
    let stale_source_work_item_id = format!("auto-contract-output-retry:{stage_id}:stale");
    let normal_work_item_id = format!("p058-invoke:{stage_id}:2");
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.stage_id = "stage_test".into();
    stage.retry_reason = Some("auto_contract_output_retry:docs_guardian".into());
    stages::insert(&pool, &stage).await.unwrap();

    insert_p091_authority_row(
        &pool,
        &authority_id,
        run_id,
        "stage_test",
        stage_id,
        "targeted_agent_retry",
        "active",
        Some(&stale_source_work_item_id),
    )
    .await;

    sqlx::query(
        r#"INSERT INTO agent_executions
           (id, stage_execution_id, agent_id, provider, provider_family, model, status,
            started_at, completed_at, owner_kind, owner_id)
           VALUES (?1, ?2, 'proposal_implementation_auditor', 'codex', 'codex', 'gpt-5.6',
                   'completed', ?3, ?4, 'stage_execution', ?2)"#,
    )
    .bind(agent_execution_id.to_string())
    .bind(stage_id.to_string())
    .bind(now.to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: normal_work_item_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "proposal_implementation_auditor",
                "provider": "codex",
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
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
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let item = work_items::find_by_id(&pool, &normal_work_item_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, db::work_item::WorkItemStatus::Completed);
    let authority = retry_stage_execution_authorities::find_by_id(&pool, &authority_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        authority.authority_state,
        domain::retry_authority::RetryAuthorityState::Terminalized
    );
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("stale_targeted_authority_superseded_by_normal_invoke")
    );
    let advance = work_items::find_by_id(
        &pool,
        &format!("advance-after-invoke:{normal_work_item_id}"),
    )
    .await
    .unwrap()
    .expect("normal completion should enqueue post-invoke advance");
    assert_eq!(advance.status, db::work_item::WorkItemStatus::Pending);
    let advance_payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
    assert!(advance_payload.get("retry_authority_id").is_none());
    assert!(advance_payload.get("target_stage_execution_id").is_none());
}

#[tokio::test]
async fn terminal_targeted_advance_recovery_terminalizes_authority_and_clears_failure() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let authority_id = format!("p091-retry-authority:{stage_id}");
    let advance_id = format!("advance-after-invoke:auto-contract-output-retry:{stage_id}:source");
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("stage_test".into());
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_id, run_id, StageStatus::Blocked);
    stage.stage_id = "stage_test".into();
    stage.retry_reason = Some("auto_contract_output_retry:security_checker".into());
    stages::insert(&pool, &stage).await.unwrap();

    insert_p091_authority_row(
        &pool,
        &authority_id,
        run_id,
        "stage_test",
        stage_id,
        "targeted_agent_retry",
        "active",
        Some("auto-contract-output-retry:legacy"),
    )
    .await;

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: advance_id.clone(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({
                "schema_version": "advance_run_payload.v1",
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "target_stage_execution_id": stage_id.to_string(),
                "retry_authority_id": authority_id.clone(),
                "enqueue_reason": "post_invoke",
                "reason": "invoke_agent_completed"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Failed,
            run_id: Some(run_id),
            stage_id: Some("stage_test".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: Some(format!(
                "advance_run_target_unexpected_terminal: target stage {stage_id} is blocked while authority {authority_id} is active"
            )),
        },
    )
    .await
    .unwrap();

    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(8),
    );
    recovery.run_startup_repair().await.unwrap();

    let authority = retry_stage_execution_authorities::find_by_id(&pool, &authority_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        authority.authority_state,
        domain::retry_authority::RetryAuthorityState::Terminalized
    );
    assert_eq!(
        authority.terminal_reason.as_deref(),
        Some("target_stage_terminal")
    );
    let item = work_items::find_by_id(&pool, &advance_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.status, db::work_item::WorkItemStatus::Completed);
    assert!(item.last_error.is_none());
}

#[tokio::test]
async fn test_retry_stage_creates_new_attempt_and_skips_old() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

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

    // Old stage must be settled as Skipped.
    let old = stages::find_by_id(&pool, old_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        old.status,
        StageStatus::Skipped,
        "old stage execution must be settled as Skipped after retry"
    );
    assert_eq!(
        old.settlement_kind,
        Some(domain::stage::StageSettlementKind::Skipped),
        "settlement_kind must be Skipped"
    );

    // A new stage execution must exist with attempt_number = 2 and status Pending.
    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let new_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "flaky_stage" && s.attempt_number == 2)
        .expect("new stage execution with attempt_number=2 must exist after retry");

    assert_eq!(
        new_stage.status,
        StageStatus::Pending,
        "new stage execution must start as Pending"
    );

    let updated_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated_run.status,
        RunStatus::Running,
        "stage retry must resume a blocked/failed run"
    );
    assert_eq!(
        updated_run.current_state.as_deref(),
        Some("flaky_stage"),
        "stage retry must make the requested stage the active workflow state"
    );
}

#[tokio::test]
async fn p091_targeted_advance_uses_explicit_stage_execution_under_sibling_pressure() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    let sibling_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_6_implementation_approval".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut target = make_stage(target_id, run_id, StageStatus::Pending);
    target.stage_id = "state_6_implementation_approval".into();
    target.stage_type = Some("manual_gate".into());
    target.started_at = now;
    target.attempt_number = 2;
    stages::insert(&pool, &target).await.unwrap();

    let mut sibling = make_stage(sibling_id, run_id, StageStatus::Pending);
    sibling.stage_id = "state_6_implementation_approval".into();
    sibling.stage_type = Some("manual_gate".into());
    sibling.started_at = now + chrono::Duration::seconds(1);
    sibling.attempt_number = 3;
    stages::insert(&pool, &sibling).await.unwrap();

    retry_stage_execution_authorities::create_active(
        &pool,
        &domain::retry_authority::RetryStageExecutionAuthority {
            id: "p091-target-authority".to_string(),
            run_id,
            stage_id: "state_6_implementation_approval".to_string(),
            target_stage_execution_id: target_id,
            entry_kind: domain::retry_authority::RetryAuthorityEntryKind::FullStageRetry,
            source_command_journal_id: None,
            source_retry_work_item_id: Some("advance-target".to_string()),
            source_invoke_work_item_id: None,
            source_agent_execution_id: None,
            authority_state: domain::retry_authority::RetryAuthorityState::Active,
            created_at: now,
            updated_at: now,
            terminal_reason: None,
        },
    )
    .await
    .unwrap();

    let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id.to_string(),
        "stage_id": "state_6_implementation_approval",
        "target_stage_execution_id": target_id.to_string(),
        "retry_authority_id": "p091-target-authority",
        "enqueue_reason": "retry_stage",
        "reason": "operator_full_stage_retry"
    }))
    .unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(64),
        WorkQueue::new(pool.clone()),
    );
    orchestrator
        .advance_run_from_payload(&payload)
        .await
        .unwrap();

    let target_after = stages::find_by_id(&pool, target_id).await.unwrap().unwrap();
    let sibling_after = stages::find_by_id(&pool, sibling_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(target_after.status, StageStatus::WaitingApproval);
    assert_eq!(sibling_after.status, StageStatus::Pending);
}

#[tokio::test]
async fn p091_completed_targeted_retry_advances_the_workflow() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_6_implementation_approval".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut target = make_stage(target_id, run_id, StageStatus::Completed);
    target.stage_id = "state_6_implementation_approval".into();
    target.stage_type = Some("manual_gate".into());
    target.started_at = now;
    target.completed_at = Some(now);
    target.attempt_number = 2;
    stages::insert(&pool, &target).await.unwrap();

    let mut approval = make_approval(
        run_id,
        "state_6_implementation_approval",
        ApprovalDecision::Granted,
    );
    approval.decided_at = Some(now);
    approvals::insert(&pool, &approval).await.unwrap();

    let authority_id = "p091-completed-target-authority";
    retry_stage_execution_authorities::create_active(
        &pool,
        &RetryStageExecutionAuthority {
            id: authority_id.to_string(),
            run_id,
            stage_id: "state_6_implementation_approval".to_string(),
            target_stage_execution_id: target_id,
            entry_kind: RetryAuthorityEntryKind::FullStageRetry,
            source_command_journal_id: None,
            source_retry_work_item_id: Some("advance-completed-target".to_string()),
            source_invoke_work_item_id: Some("invoke-completed-target".to_string()),
            source_agent_execution_id: None,
            authority_state: RetryAuthorityState::Active,
            created_at: now,
            updated_at: now,
            terminal_reason: None,
        },
    )
    .await
    .unwrap();

    let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id.to_string(),
        "stage_id": "state_6_implementation_approval",
        "target_stage_execution_id": target_id.to_string(),
        "retry_authority_id": authority_id,
        "source_stage_execution_id": target_id.to_string(),
        "source_invoke_work_item_id": "invoke-completed-target",
        "enqueue_reason": "post_invoke_completion",
        "reason": "invoke_agent_completed"
    }))
    .unwrap();
    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(64),
        WorkQueue::new(pool.clone()),
    );
    orchestrator
        .advance_run_from_payload(&payload)
        .await
        .unwrap();

    let advanced_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        advanced_run.current_state.as_deref(),
        Some("state_7_implementation_started"),
        "a completed targeted retry must evaluate the workflow transition"
    );
    let authority = retry_stage_execution_authorities::find_by_id(&pool, authority_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
}

async fn seed_p091_runtime_target_case(
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    idea_id: IdeaId,
    target_id: StageExecutionId,
    stage_id: &str,
    status: StageStatus,
) {
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some(stage_id.to_string());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(pool, &run).await.unwrap();
    let mut target = make_stage(target_id, run_id, status);
    target.stage_id = stage_id.to_string();
    stages::insert(pool, &target).await.unwrap();
}

async fn insert_p091_authority_row(
    pool: &sqlx::SqlitePool,
    authority_id: &str,
    run_id: RunId,
    stage_id: &str,
    target_stage_execution_id: StageExecutionId,
    entry_kind: &str,
    authority_state: &str,
    source_invoke_work_item_id: Option<&str>,
) {
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, authority_state, created_at, updated_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
    )
    .bind(authority_id)
    .bind(run_id.to_string())
    .bind(stage_id)
    .bind(target_stage_execution_id.to_string())
    .bind(entry_kind)
    .bind(source_invoke_work_item_id)
    .bind(authority_state)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .unwrap();
}

fn p091_advance_payload(
    run_id: RunId,
    stage_id: &str,
    target_stage_execution_id: StageExecutionId,
    retry_authority_id: &str,
) -> domain::retry_authority::AdvanceRunPayloadV1 {
    domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version": "advance_run_payload.v1",
        "run_id": run_id.to_string(),
        "stage_id": stage_id,
        "target_stage_execution_id": target_stage_execution_id.to_string(),
        "retry_authority_id": retry_authority_id,
        "enqueue_reason": "retry_stage",
        "reason": "operator_full_stage_retry"
    }))
    .unwrap()
}

#[tokio::test]
async fn p091_runtime_advance_matrix_returns_typed_target_authority_outcomes() {
    let pool = test_pool().await;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        event_bus::new_bus(64),
        WorkQueue::new(pool.clone()),
    );

    let missing_run = RunId::new();
    let missing_target = StageExecutionId::new();
    let error = orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            missing_run,
            "implement",
            missing_target,
            "missing-authority",
        ))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("advance_run_target_missing"));

    let payload_run = RunId::new();
    let payload_idea = IdeaId::new();
    let other_run = RunId::new();
    let other_idea = IdeaId::new();
    let wrong_run_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        payload_run,
        payload_idea,
        StageExecutionId::new(),
        "implement",
        StageStatus::Pending,
    )
    .await;
    seed_p091_runtime_target_case(
        &pool,
        other_run,
        other_idea,
        wrong_run_target,
        "implement",
        StageStatus::Pending,
    )
    .await;
    let error = orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            payload_run,
            "implement",
            wrong_run_target,
            "missing-authority",
        ))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("advance_run_target_wrong_run"));

    let wrong_stage_run = RunId::new();
    let wrong_stage_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        wrong_stage_run,
        IdeaId::new(),
        wrong_stage_target,
        "other_stage",
        StageStatus::Pending,
    )
    .await;
    let error = orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            wrong_stage_run,
            "implement",
            wrong_stage_target,
            "missing-authority",
        ))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("advance_run_target_wrong_stage"));

    let terminal_run = RunId::new();
    let terminal_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        terminal_run,
        IdeaId::new(),
        terminal_target,
        "implement",
        StageStatus::Completed,
    )
    .await;
    insert_p091_authority_row(
        &pool,
        "auth-terminal-active",
        terminal_run,
        "implement",
        terminal_target,
        "full_stage_retry",
        "active",
        None,
    )
    .await;
    orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            terminal_run,
            "implement",
            terminal_target,
            "auth-terminal-active",
        ))
        .await
        .unwrap();
    let terminal_authority =
        retry_stage_execution_authorities::find_by_id(&pool, "auth-terminal-active")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        terminal_authority.authority_state,
        domain::retry_authority::RetryAuthorityState::Terminalized
    );
    assert_eq!(
        terminal_authority.terminal_reason.as_deref(),
        Some("target_stage_terminal")
    );

    let superseded_run = RunId::new();
    let superseded_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        superseded_run,
        IdeaId::new(),
        superseded_target,
        "implement",
        StageStatus::Pending,
    )
    .await;
    insert_p091_authority_row(
        &pool,
        "auth-superseded",
        superseded_run,
        "implement",
        superseded_target,
        "full_stage_retry",
        "superseded",
        None,
    )
    .await;
    orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            superseded_run,
            "implement",
            superseded_target,
            "auth-superseded",
        ))
        .await
        .unwrap();
    assert_eq!(
        stages::find_by_id(&pool, superseded_target)
            .await
            .unwrap()
            .unwrap()
            .status,
        StageStatus::Pending
    );

    let mismatch_run = RunId::new();
    let mismatch_target = StageExecutionId::new();
    let authority_target = StageExecutionId::new();
    seed_p091_runtime_target_case(
        &pool,
        mismatch_run,
        IdeaId::new(),
        mismatch_target,
        "implement",
        StageStatus::Pending,
    )
    .await;
    let mut other_target = make_stage(authority_target, mismatch_run, StageStatus::Pending);
    other_target.stage_id = "implement".into();
    stages::insert(&pool, &other_target).await.unwrap();
    insert_p091_authority_row(
        &pool,
        "auth-target-mismatch",
        mismatch_run,
        "implement",
        authority_target,
        "full_stage_retry",
        "active",
        None,
    )
    .await;
    let error = orchestrator
        .advance_run_from_payload(&p091_advance_payload(
            mismatch_run,
            "implement",
            mismatch_target,
            "auth-target-mismatch",
        ))
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("advance_run_authority_target_mismatch"));
}

async fn seed_p091_post_invoke_settlement_case(
    pool: &sqlx::SqlitePool,
    entry_kind: &str,
    should_fail: bool,
) -> (RunId, StageExecutionId, StageExecutionId, String) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    let sibling_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let invoke_id = format!("invoke-{entry_kind}-{should_fail}-{target_id}");
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_8_implementation_continued".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(pool, &run).await.unwrap();

    let now = Utc::now();
    let mut target = make_stage(target_id, run_id, StageStatus::Running);
    target.stage_id = "state_8_implementation_continued".into();
    target.started_at = now;
    target.attempt_number = 2;
    stages::insert(pool, &target).await.unwrap();
    let mut sibling = make_stage(sibling_id, run_id, StageStatus::Pending);
    sibling.stage_id = "state_8_implementation_continued".into();
    sibling.started_at = now + chrono::Duration::seconds(1);
    sibling.attempt_number = 3;
    stages::insert(pool, &sibling).await.unwrap();

    insert_p091_authority_row(
        pool,
        "auth-post-invoke-e2e",
        run_id,
        "state_8_implementation_continued",
        target_id,
        entry_kind,
        "active",
        Some(&invoke_id),
    )
    .await;

    let mut execution = make_agent_execution(
        target_id,
        if should_fail {
            AgentStatus::Failed
        } else {
            AgentStatus::Completed
        },
    );
    execution.id = agent_execution_id;
    execution.agent_id = "code_writer".into();
    execution.provider = "junie".into();
    execution.completed_at = Some(now);
    agent_executions::insert(pool, &execution).await.unwrap();

    work_items::enqueue(
        pool,
        &db::work_item::WorkItem {
            id: invoke_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_8_implementation_continued",
                "stage_execution_id": target_id.to_string(),
                "task_name": "continue_implementation",
                "agent_id": "code_writer",
                "provider": "junie",
                "task_index": 0,
                "total_tasks": 1,
                "target_stage_execution_id": target_id.to_string(),
                "retry_authority_id": "auth-post-invoke-e2e",
                "targeted_retry": {
                    "retry_authority_id": "auth-post-invoke-e2e",
                    "source_agent_execution_id": agent_execution_id.to_string()
                },
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_8_implementation_continued".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    (run_id, target_id, sibling_id, invoke_id)
}

#[tokio::test]
async fn p091_post_invoke_completion_failure_settle_exact_retry_target_end_to_end() {
    for (entry_kind, should_fail, expected_status) in [
        ("full_stage_retry", false, StageStatus::Completed),
        ("full_stage_retry", true, StageStatus::Failed),
        ("targeted_agent_retry", false, StageStatus::Completed),
        ("targeted_agent_retry", true, StageStatus::Failed),
    ] {
        let pool = test_pool().await;
        let (run_id, target_id, sibling_id, invoke_id) =
            seed_p091_post_invoke_settlement_case(&pool, entry_kind, should_fail).await;
        let queue = WorkQueue::new(pool.clone());
        if should_fail {
            queue.fail(&invoke_id, "provider failed").await.unwrap();
        } else {
            queue.complete(&invoke_id).await.unwrap();
        }

        let advance = work_items::list_by_run(&pool, run_id)
            .await
            .unwrap()
            .into_iter()
            .find(|item| {
                item.kind == db::work_item::WorkItemKind::AdvanceRun
                    && item.status == db::work_item::WorkItemStatus::Pending
            })
            .expect("post-invoke AdvanceRun should be enqueued");
        let payload =
            domain::retry_authority::AdvanceRunPayloadV1::parse_json(&advance.payload_json)
                .unwrap();
        assert_eq!(
            payload.target_stage_execution_id,
            Some(target_id),
            "{entry_kind}/{should_fail} must preserve target"
        );

        let orchestrator = Orchestrator::new(
            pool.clone(),
            event_bus::new_bus(64),
            WorkQueue::new(pool.clone()),
        );
        orchestrator
            .advance_run_from_payload(&payload)
            .await
            .unwrap();

        let target = stages::find_by_id(&pool, target_id).await.unwrap().unwrap();
        let sibling = stages::find_by_id(&pool, sibling_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            target.status, expected_status,
            "{entry_kind}/{should_fail} must settle intended target"
        );
        assert_eq!(
            sibling.status,
            StageStatus::Pending,
            "{entry_kind}/{should_fail} must not settle sibling retry execution"
        );
    }
}

async fn seed_p092_stranded_retry_payload_case(
    pool: &sqlx::SqlitePool,
) -> (RunId, StageExecutionId, StageExecutionId, String) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let target_id = StageExecutionId::new();
    let stale_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let invoke_id = format!("auto-contract-output-retry:{target_id}:old-agent");
    let now = Utc::now();
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("state_8_implementation_continued".into());
    runs::insert(pool, &run).await.unwrap();

    let mut target = make_stage(target_id, run_id, StageStatus::Running);
    target.stage_id = "state_8_implementation_continued".into();
    target.attempt_number = 2;
    stages::insert(pool, &target).await.unwrap();
    let mut stale = make_stage(stale_id, run_id, StageStatus::Failed);
    stale.stage_id = "state_8_implementation_continued".into();
    stale.attempt_number = 1;
    stages::insert(pool, &stale).await.unwrap();

    insert_p091_authority_row(
        pool,
        &format!("p091-retry-authority:{target_id}"),
        run_id,
        "state_8_implementation_continued",
        target_id,
        "targeted_agent_retry",
        "active",
        Some(&invoke_id),
    )
    .await;

    let mut execution = make_agent_execution(target_id, AgentStatus::Completed);
    execution.id = agent_execution_id;
    execution.agent_id = "code_writer".into();
    execution.provider = "junie".into();
    execution.completed_at = Some(now);
    agent_executions::insert(pool, &execution).await.unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(pool, &facts)
        .await
        .unwrap();

    work_items::enqueue(
        pool,
        &db::work_item::WorkItem {
            id: invoke_id.clone(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_8_implementation_continued",
                "stage_execution_id": target_id.to_string(),
                "target_stage_execution_id": stale_id.to_string(),
                "source_stage_execution_id": stale_id.to_string(),
                "source_agent_execution_id": "old-agent",
                "source_work_item_id": "old-work-item",
                "retry_authority_id": format!("p091-retry-authority:{target_id}"),
                "targeted_retry": {
                    "retry_authority_id": format!("p091-retry-authority:{target_id}"),
                    "source_stage_execution_id": stale_id.to_string(),
                    "source_agent_execution_id": "old-agent",
                    "source_work_item_id": "old-work-item"
                },
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_8_implementation_continued".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();

    (run_id, target_id, stale_id, invoke_id)
}

#[tokio::test]
async fn p092_startup_diagnostic_records_stranded_retry_and_skips_generic_requeue() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, _target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery.run_startup_repair().await.unwrap();

    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Running);
    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].mode, "diagnostic");
    assert_eq!(
        events[0].reason_code,
        "retry_payload_stale_target_stage_repaired"
    );
    assert!(!events[0].repaired);
    assert_eq!(
        events[0].repaired_fields_json.as_ref().unwrap(),
        &serde_json::json!([
            "target_stage_execution_id",
            "source_stage_execution_id",
            "source_agent_execution_id",
            "source_work_item_id"
        ])
    );
}

#[tokio::test]
async fn p082_retry_agent_execution_stale_rejection_writes_valid_r08_readback() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stale_stage_id = StageExecutionId::new();
    let latest_stage_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stale_stage = make_stage(stale_stage_id, run_id, StageStatus::Failed);
    stale_stage.stage_id = "review".into();
    stale_stage.started_at = now;
    stages::insert(&pool, &stale_stage).await.unwrap();

    let mut latest_stage = make_stage(latest_stage_id, run_id, StageStatus::Failed);
    latest_stage.stage_id = "review".into();
    latest_stage.started_at = now + chrono::Duration::seconds(1);
    stages::insert(&pool, &latest_stage).await.unwrap();

    let mut stale_execution = make_agent_execution(stale_stage_id, AgentStatus::Failed);
    stale_execution.completed_at = Some(now);
    let stale_agent_execution_id = stale_execution.id;
    agent_executions::insert(&pool, &stale_execution)
        .await
        .unwrap();

    let latest_execution = make_agent_execution(latest_stage_id, AgentStatus::Failed);
    let latest_agent_execution_id = latest_execution.id;
    agent_executions::insert(&pool, &latest_execution)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let err = match handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "review".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(stale_agent_execution_id),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
    {
        Ok(_) => panic!("stale targeted retry must be rejected before mutation"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("stale stage execution"),
        "unexpected retry rejection: {err:#}"
    );

    let row = sqlx::query(
        r#"SELECT payload_json, error
           FROM command_journal
           WHERE run_id = ?1 AND command_type = 'RetryStage'
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("retry command journal row");
    let payload_json: String = row.get("payload_json");
    let error: String = row.get("error");
    assert!(
        !payload_json.contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );

    let envelope = recovery_matrix::parse_command_journal_error_envelope(&error)
        .expect("RetryAgentExecution rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R08"));
    assert_eq!(
        readback["recovery_reason_code"],
        serde_json::json!(recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE)
    );
    let guidance = &readback["recovery_retry_identifier_guidance"];
    assert_eq!(
        guidance["provided_identifier_kind"],
        serde_json::json!("unknown")
    );
    assert_eq!(
        guidance["expected_identifier_kind"],
        serde_json::json!("stage_execution_uuid")
    );
    assert_eq!(
        guidance["valid_identifier_examples"],
        serde_json::json!([latest_agent_execution_id.to_string()])
    );
}

#[tokio::test]
async fn p092_startup_enforce_completes_stranded_retry_and_enqueues_targeted_advance() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery.run_startup_repair().await.unwrap();

    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Completed);
    let payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    assert_eq!(
        payload["target_stage_execution_id"],
        serde_json::json!(target_id.to_string())
    );
    assert!(payload.get("source_stage_execution_id").is_none());
    assert!(payload.get("source_agent_execution_id").is_none());
    assert!(payload.get("source_work_item_id").is_none());

    let advance = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| {
            item.kind == db::work_item::WorkItemKind::AdvanceRun
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .expect("P092 recovery should enqueue post-invoke AdvanceRun");
    let advance_payload =
        domain::retry_authority::AdvanceRunPayloadV1::parse_json(&advance.payload_json).unwrap();
    assert_eq!(advance_payload.target_stage_execution_id, Some(target_id));

    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].mode, "enforce");
    assert!(events[0].repaired);
}

#[tokio::test]
async fn p092_live_helper_promotes_existing_diagnostic_row_idempotently() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _diagnostic =
        EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();
    drop(_diagnostic);
    let _enforce = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let repaired = recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    assert_eq!(repaired, 1);
    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Completed);
    let advance = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|item| {
            item.kind == db::work_item::WorkItemKind::AdvanceRun
                && item.status == db::work_item::WorkItemStatus::Pending
        })
        .expect("live helper should enqueue post-invoke AdvanceRun");
    let advance_payload =
        domain::retry_authority::AdvanceRunPayloadV1::parse_json(&advance.payload_json).unwrap();
    assert_eq!(advance_payload.target_stage_execution_id, Some(target_id));

    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].mode, "enforce");
    assert!(events[0].repaired);
}

#[tokio::test]
async fn p092_live_helper_honors_configured_batch_limit() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let _batch = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_BATCH_LIMIT", "1");
    let pool = test_pool().await;
    let (_first_run_id, _first_target_id, _first_stale_id, first_invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let (_second_run_id, _second_target_id, _second_stale_id, second_invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    let repaired = recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    assert_eq!(repaired, 1);
    let first = work_items::find_by_id(&pool, &first_invoke_id)
        .await
        .unwrap()
        .unwrap();
    let second = work_items::find_by_id(&pool, &second_invoke_id)
        .await
        .unwrap()
        .unwrap();
    let completed = [first.status, second.status]
        .into_iter()
        .filter(|status| *status == db::work_item::WorkItemStatus::Completed)
        .count();
    assert_eq!(completed, 1, "batch limit must cap repairs per live tick");
}

#[tokio::test]
async fn p092_live_helper_emits_source_provenance_reason_for_source_only_repair() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let mut invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    payload["target_stage_execution_id"] = serde_json::json!(target_id.to_string());
    invoke.payload_json = serde_json::to_string(&payload).unwrap();
    sqlx::query("UPDATE work_items SET payload_json = ?1 WHERE id = ?2")
        .bind(&invoke.payload_json)
        .bind(&invoke_id)
        .execute(&pool)
        .await
        .unwrap();
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].reason_code,
        "retry_payload_source_provenance_ignored_for_target"
    );
}

#[tokio::test]
async fn p092_live_helper_emits_valid_recovery_reason_for_clean_stranded_retry() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    payload["target_stage_execution_id"] = serde_json::json!(target_id.to_string());
    payload
        .as_object_mut()
        .unwrap()
        .remove("source_stage_execution_id");
    payload
        .as_object_mut()
        .unwrap()
        .remove("source_agent_execution_id");
    payload
        .as_object_mut()
        .unwrap()
        .remove("source_work_item_id");
    sqlx::query("UPDATE work_items SET payload_json = ?1 WHERE id = ?2")
        .bind(serde_json::to_string(&payload).unwrap())
        .bind(&invoke_id)
        .execute(&pool)
        .await
        .unwrap();
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].reason_code,
        "valid_retry_invoke_completion_recovered"
    );
}

#[tokio::test]
async fn p092_live_helper_disabled_records_excluded_counter() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "1");
    let pool = test_pool().await;
    let (run_id, _target_id, _stale_id, invoke_id) =
        seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(64),
    );

    let repaired = recovery
        .run_p092_retry_payload_recovery_for_active_runs()
        .await
        .unwrap();

    assert_eq!(repaired, 0);
    let invoke = work_items::find_by_id(&pool, &invoke_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoke.status, db::work_item::WorkItemStatus::Running);
    let events = retry_payload_recovery_events::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].diagnostic_json.as_ref().unwrap()["excluded_total"],
        serde_json::json!(1)
    );
    assert_eq!(
        events[0].diagnostic_json.as_ref().unwrap()["disabled"],
        serde_json::json!(1)
    );
}
