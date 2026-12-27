fn make_retry_orchestrator(pool: sqlx::PgPool, bus_capacity: usize) -> Orchestrator {
    Orchestrator::new(pool.clone(), event_bus::new_bus(bus_capacity), WorkQueue::new(pool))
}

async fn rar_seed_stage(
    pool: &sqlx::PgPool,
    id: StageExecutionId,
    run_id: RunId,
    stage_id: &str,
    status: StageStatus,
    attempt_number: i64,
    started_at: Option<chrono::DateTime<Utc>>,
    stage_type: Option<&str>,
    retry_reason: Option<&str>,
) {
    let mut stage = make_stage(id, run_id, status);
    stage.stage_id = stage_id.into();
    stage.attempt_number = attempt_number;
    if let Some(ts) = started_at {
        stage.started_at = ts;
        if stage.status == StageStatus::Completed {
            stage.completed_at = Some(ts);
            stage.settlement_kind = Some(StageSettlementKind::Completed);
        }
    }
    stage.stage_type = stage_type.map(str::to_owned);
    stage.retry_reason = retry_reason.map(str::to_owned);
    stages::insert(pool, &stage).await.unwrap();
}

async fn rar_seed_workflow_run(
    pool: &sqlx::PgPool,
    idea_id: IdeaId,
    run_id: RunId,
    state_id: &str,
) {
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some(state_id.into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(pool, &run).await.unwrap();
}

async fn rar_seed_active_authority(
    pool: &sqlx::PgPool,
    id: String,
    run_id: RunId,
    stage_id: &str,
    target_id: StageExecutionId,
    entry_kind: RetryAuthorityEntryKind,
    source_command_journal_id: Option<&str>,
    source_retry_work_item_id: Option<&str>,
    source_invoke_work_item_id: Option<&str>,
    now: chrono::DateTime<Utc>,
) {
    retry_stage_execution_authorities::create_active(
        pool,
        &RetryStageExecutionAuthority {
            id,
            run_id,
            stage_id: stage_id.into(),
            target_stage_execution_id: target_id,
            entry_kind,
            source_command_journal_id: source_command_journal_id.map(str::to_owned),
            source_retry_work_item_id: source_retry_work_item_id.map(str::to_owned),
            source_invoke_work_item_id: source_invoke_work_item_id.map(str::to_owned),
            source_agent_execution_id: None,
            authority_state: RetryAuthorityState::Active,
            created_at: now,
            updated_at: now,
            terminal_reason: None,
        },
    )
    .await
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn rar_enqueue_work(
    pool: &sqlx::PgPool,
    id: String,
    kind: WorkItemKind,
    run_id: RunId,
    stage_id: &str,
    status: WorkItemStatus,
    attempt_count: i64,
    payload: serde_json::Value,
    last_error: Option<String>,
    now: chrono::DateTime<Utc>,
) {
    work_items::enqueue(
        pool,
        &db::work_item::WorkItem {
            id,
            kind,
            payload_json: payload.to_string(),
            status,
            run_id: Some(run_id),
            stage_id: Some(stage_id.into()),
            created_at: now,
            scheduled_at: now,
            attempt_count,
            last_error,
        },
    )
    .await
    .unwrap();
}

async fn rar_insert_completed_exec(
    pool: &sqlx::PgPool,
    exec_id: AgentExecutionId,
    stage_id: StageExecutionId,
    agent_id: &str,
    provider: &str,
    family: &str,
    model: &str,
    now: chrono::DateTime<Utc>,
) {
    pg_test_support::execute!(
        pool,
        r#"INSERT INTO agent_executions
           (id, stage_execution_id, agent_id, provider, provider_family, model, status,
            started_at, completed_at, owner_kind, owner_id)
           VALUES ($1, $2, $3, $4, $5, $6, 'completed', $7, $7, 'stage_execution', $2)"#,
        exec_id.to_string(),
        stage_id.to_string(),
        agent_id,
        provider,
        family,
        model,
        now.to_rfc3339(),
    );
}

#[tokio::test]
async fn p091_startup_orphan_repair_enforce_settles_retry_with_recovered_authority() {
    let _env_lock = P091_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;
    let (idea_id, run_id, orphan_id) = new_stage_ids();
    let sibling_id = StageExecutionId::new();
    seed_run_at(&pool, idea_id, run_id, RunStatus::Running, "stage_test").await;
    let now = Utc::now();
    rar_seed_stage(&pool, orphan_id, run_id, "stage_test", StageStatus::Pending, 2, Some(now), None, None).await;
    rar_seed_stage(
        &pool,
        sibling_id,
        run_id,
        "stage_test",
        StageStatus::Completed,
        3,
        Some(now + chrono::Duration::seconds(1)),
        None,
        None,
    )
    .await;

    test_recovery_service(&pool, 8).run_startup_repair().await.unwrap();
    let row = sqlx::query("SELECT status, settlement_kind, terminal_reason FROM stage_executions WHERE id = $1")
        .bind(orphan_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("status"), "skipped");
    assert_eq!(row.get::<String, _>("settlement_kind"), "skipped");
    assert_eq!(row.get::<String, _>("terminal_reason"), "stale_retry_recovered");

    let authority = retry_stage_execution_authorities::find_by_id(&pool, &format!("p091-recovered-orphan:{orphan_id}"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(authority.authority_state.to_string(), "recovered_orphan");
    assert_eq!(authority.terminal_reason.as_deref(), Some("stale_retry_recovered"));
    assert!(
        work_items::list_by_run(&pool, run_id).await.unwrap().iter().all(|i| i.kind != WorkItemKind::AdvanceRun),
        "generic startup_catchup must not resurrect a run solely because of the pre-repair orphan"
    );
}

#[tokio::test]
async fn targeted_blocked_review_synthesis_reuses_retry_stage() {
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH, IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    std::fs::create_dir_all(&implementation_dir).unwrap();

    let (idea_id, run_id, retry_stage_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let frozen = workflow::compiler::compile(&test_workflow_yaml_path(), &test_agent_catalog_yaml_path()).unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    set_frozen_inputs(&mut run, frozen.workflow_snapshot_json, frozen.catalog_snapshot_json);
    freeze_file_transport(&mut run);
    runs::insert(&pool, &run).await.unwrap();

    let mut retry_stage = make_stage(retry_stage_id, run_id, StageStatus::Pending);
    retry_stage.stage_id = "state_9_implementation_reviewed".into();
    retry_stage.label = "Implementation reviewed against proposal".into();
    retry_stage.iteration = 40;
    retry_stage.attempt_number = 15;
    retry_stage.retry_reason = Some("operator_retry".into());
    stages::insert(&pool, &retry_stage).await.unwrap();
    let authority_id = format!("p091-retry-authority:{retry_stage_id}");
    rar_seed_active_authority(
        &pool,
        authority_id.clone(),
        run_id,
        "state_9_implementation_reviewed",
        retry_stage_id,
        RetryAuthorityEntryKind::FullStageRetry,
        Some("journal-targeted-review"),
        Some(&retry_stage_id.to_string()),
        None,
        Utc::now(),
    )
    .await;

    let raw_path = implementation_dir.join("self-assessment.json");
    let raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true, "verification_green": false,
        "remaining_code_tasks": [], "handoff_tasks": [], "known_risks": [],
        "tests_run": [], "docs_impacted": []
    });
    std::fs::write(&raw_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
    let artifact = Artifact {
        stage_id: "state_10_implementation_refined".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        file_path: raw_path.to_string_lossy().into_owned(),
        provider: "test".into(),
        ..crate::test_records::test_artifact(run_id)
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let summary = parse_implementation_self_assessment_v2(
        &raw,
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
        &pool, run_id, artifact.id, &artifact.contract_id, &summary, artifact.created_at,
    )
    .await
    .unwrap();

    let payload = p091_advance_payload(run_id, "state_9_implementation_reviewed", retry_stage_id, &authority_id);
    make_retry_orchestrator(pool.clone(), 16).advance_run_from_payload(&payload).await.unwrap();
    assert_eq!(
        stored_stage(&pool, retry_stage_id).await.status,
        StageStatus::Completed,
        "blocked review synthesis must settle the targeted retry stage itself"
    );
    let same_state: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "state_9_implementation_reviewed")
        .collect();
    assert_eq!(same_state.len(), 1, "targeted blocked-review synthesis must not fork a sibling review stage");
    assert_eq!(
        retry_stage_execution_authorities::find_by_id(&pool, &authority_id).await.unwrap().unwrap().authority_state,
        RetryAuthorityState::Terminalized
    );
}

async fn seed_p091_orphan_candidate(pool: &sqlx::PgPool, suffix: &str) -> (RunId, StageExecutionId) {
    let (idea_id, run_id, orphan_id) = new_stage_ids();
    let sibling_id = StageExecutionId::new();
    seed_run_at(pool, idea_id, run_id, RunStatus::Running, "stage_test").await;
    let now = Utc::now();
    let mut orphan = make_stage(orphan_id, run_id, StageStatus::Pending);
    orphan.attempt_number = 2;
    orphan.started_at = now;
    orphan.label = format!("Orphan {suffix}");
    stages::insert(pool, &orphan).await.unwrap();
    rar_seed_stage(
        pool,
        sibling_id,
        run_id,
        "stage_test",
        StageStatus::Completed,
        3,
        Some(now + chrono::Duration::seconds(1)),
        None,
        None,
    )
    .await;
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

async fn p091_latest_repair_sample_reasons(pool: &sqlx::PgPool) -> Vec<String> {
    sqlx::query("SELECT bounded_samples_json FROM p091_orphan_repair_passes")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .flat_map(|row| {
            row.get::<Option<String>, _>("bounded_samples_json")
                .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default()
        })
        .filter_map(|s| s.get("reason").and_then(|r| r.as_str()).map(str::to_string))
        .collect()
}

#[tokio::test]
async fn p091_startup_orphan_repair_preserves_legitimate_waits() {
    let _env_lock = P091_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;
    let now = Utc::now();

    let (approval_run, approval_stage) = seed_p091_orphan_candidate(&pool, "approval").await;
    approvals::insert(&pool, &make_approval(approval_run, "stage_test", ApprovalDecision::Pending)).await.unwrap();

    let (side_effect_run, side_effect_stage) = seed_p091_orphan_candidate(&pool, "side-effect").await;
    side_effects::insert(&pool, &make_p091_side_effect(side_effect_run, side_effect_stage)).await.unwrap();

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
            updated_at: now,
        },
    )
    .await
    .unwrap();

    let (live_work_run, live_work_stage) = seed_p091_orphan_candidate(&pool, "live-work").await;
    rar_enqueue_work(
        &pool,
        "p091-live-invoke".into(),
        WorkItemKind::InvokeAgent,
        live_work_run,
        "stage_test",
        WorkItemStatus::Pending,
        0,
        serde_json::json!({"run_id":live_work_run.to_string(),"stage_id":"stage_test","stage_execution_id":live_work_stage.to_string()}),
        None,
        now,
    )
    .await;

    let (_retry_after_run, retry_after_stage) = seed_p091_orphan_candidate(&pool, "retry-after").await;
    let mut execution = make_agent_execution(retry_after_stage, AgentStatus::Failed);
    execution.completed_at = Some(now);
    let execution_id = execution.id;
    agent_executions::insert(&pool, &execution).await.unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(execution_id, now);
    facts.retry_after = Some(now + chrono::Duration::minutes(5));
    facts.operator_action_hint = Some(OperatorActionHint::WaitUntilRetryAfter);
    agent_execution_runtime_facts::upsert(&pool, &facts).await.unwrap();

    let (_snapshot_run, snapshot_stage) = seed_p091_orphan_candidate(&pool, "snapshot").await;
    pg_test_support::execute!(
        &pool,
        "UPDATE stage_executions SET recovery_snapshot_json = $1 WHERE id = $2",
        r#"{"recovery_action":"wait_until_retry_after"}"#,
        snapshot_stage.to_string(),
    );

    test_recovery_service(&pool, 8).run_startup_repair().await.unwrap();
    for stage_id in [approval_stage, side_effect_stage, cursor_stage, live_work_stage, retry_after_stage, snapshot_stage] {
        assert_eq!(stored_stage(&pool, stage_id).await.status, StageStatus::Pending, "legitimate wait {stage_id} must not be repaired as stale");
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
        assert!(reasons.iter().any(|r| r == expected), "missing P091 exclusion reason {expected}; got {reasons:?}");
    }
}

#[tokio::test]
async fn p091_startup_orphan_repair_terminalizes_stale_active_authority() {
    let _env_lock = P091_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P091_STARTUP_ORPHAN_REPAIR_MODE", "enforce");
    let _disable = EnvVarRestore::set("CHAINWORKS_P091_DISABLE_STARTUP_ORPHAN_REPAIR", "0");
    let pool = test_pool().await;
    let (run_id, orphan_stage_id) = seed_p091_orphan_candidate(&pool, "active-authority").await;
    insert_p091_authority_row(&pool, "auth-stale-active", run_id, "stage_test", orphan_stage_id, "full_stage_retry", "active", None).await;

    test_recovery_service(&pool, 8).run_startup_repair().await.unwrap();
    assert_eq!(stored_stage(&pool, orphan_stage_id).await.status, StageStatus::Skipped);
    let terminal_reason: String = sqlx::query_scalar("SELECT terminal_reason FROM stage_executions WHERE id = $1")
        .bind(orphan_stage_id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(terminal_reason, "stale_retry_recovered");
    let authority = retry_stage_execution_authorities::find_by_id(&pool, "auth-stale-active").await.unwrap().unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
    assert_eq!(authority.terminal_reason.as_deref(), Some("stale_retry_recovered_after_conflict_resolution"));
}

#[tokio::test]
async fn p091_startup_recovery_requeues_abandoned_targeted_advance_by_authority() {
    let pool = test_pool().await;
    let (idea_id, run_id, target_id) = new_stage_ids();
    seed_run_at(&pool, idea_id, run_id, RunStatus::Running, "stage_test").await;
    rar_seed_stage(&pool, target_id, run_id, "stage_test", StageStatus::Pending, 2, None, None, None).await;
    insert_p091_authority_row(&pool, "auth-requeue-targeted", run_id, "stage_test", target_id, "full_stage_retry", "active", None).await;
    rar_enqueue_work(
        &pool,
        "advance-targeted-running".into(),
        WorkItemKind::AdvanceRun,
        run_id,
        "stage_test",
        WorkItemStatus::Running,
        0,
        serde_json::json!({
            "schema_version":"advance_run_payload.v1","run_id":run_id.to_string(),
            "stage_id":"stage_test","target_stage_execution_id":target_id.to_string(),
            "retry_authority_id":"auth-requeue-targeted","enqueue_reason":"abandoned_advance_requeue"
        }),
        None,
        Utc::now(),
    )
    .await;

    test_recovery_service(&pool, 8).run_startup_repair().await.unwrap();
    let item = stored_work_item(&pool, "advance-targeted-running").await;
    assert_eq!(item.status, WorkItemStatus::Pending);
    assert_eq!(item.last_error.as_deref(), Some("startup_repair_abandoned_targeted_advance_run"));
}

#[tokio::test]
async fn auto_contract_retry_authority_gap_recovery_completes_valid_legacy_invoke() {
    let pool = test_pool().await;
    let (idea_id, run_id, stage_id) = new_stage_ids();
    let source_exec_id = AgentExecutionId::new();
    let retry_exec_id = AgentExecutionId::new();
    let work_item_id = format!("auto-contract-output-retry:{stage_id}:{source_exec_id}");
    let now = Utc::now();
    seed_run_at(&pool, idea_id, run_id, RunStatus::Running, "stage_test").await;
    rar_seed_stage(
        &pool, stage_id, run_id, "stage_test", StageStatus::Running, 1, None, None,
        Some("auto_contract_output_retry:security_checker"),
    )
    .await;
    rar_insert_completed_exec(&pool, retry_exec_id, stage_id, "security_checker", "claude_acp", "claude", "sonnet", now).await;
    seed_valid_output_facts(&pool, retry_exec_id, now).await;
    rar_enqueue_work(
        &pool,
        work_item_id.clone(),
        WorkItemKind::InvokeAgent,
        run_id,
        "stage_test",
        WorkItemStatus::Running,
        1,
        serde_json::json!({
            "run_id":run_id.to_string(),"stage_id":"stage_test","stage_execution_id":stage_id.to_string(),
            "agent_id":"security_checker","provider":"claude_acp",
            "p058_claimed":{"agent_execution_id":retry_exec_id.to_string()},
            "targeted_retry":{
                "reason":"auto_contract_output_retry",
                "source_stage_execution_id":StageExecutionId::new().to_string(),
                "source_agent_execution_id":source_exec_id.to_string(),
                "source_work_item_id":"p058-invoke:source:0"
            }
        }),
        None,
        now,
    )
    .await;

    test_recovery_service(&pool, 8).run_startup_repair().await.unwrap();
    let authority = retry_stage_execution_authorities::find_active_by_target(&pool, stage_id)
        .await
        .unwrap()
        .expect("recovery should create missing authority");
    assert_eq!(authority.source_invoke_work_item_id.as_deref(), Some(work_item_id.as_str()));
    assert_eq!(authority.source_agent_execution_id.as_deref(), Some(source_exec_id.to_string().as_str()));
    let item = stored_work_item(&pool, &work_item_id).await;
    assert_eq!(item.status, WorkItemStatus::Completed);
    let payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
    assert_eq!(payload["retry_authority_id"], serde_json::json!(authority.id));
    assert_eq!(payload.pointer("/targeted_retry/retry_authority_id"), Some(&serde_json::json!(authority.id.clone())));

    let advance = work_items::find_by_id(&pool, &format!("advance-after-invoke:{work_item_id}"))
        .await
        .unwrap()
        .expect("completion should enqueue targeted post-invoke advance");
    assert_eq!(advance.status, WorkItemStatus::Pending);
    let advance_payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
    assert_eq!(advance_payload["target_stage_execution_id"], serde_json::json!(stage_id.to_string()));
    assert_eq!(advance_payload["retry_authority_id"], serde_json::json!(authority.id));
}

#[tokio::test]
async fn startup_recovery_completes_normal_invoke_blocked_by_stale_targeted_authority() {
    check_stale_authority_recovery(false).await;
    check_stale_authority_recovery(true).await;
}

async fn check_stale_authority_recovery(has_source_claim: bool) {
    let pool = test_pool().await;
    let (idea_id, run_id, stage_id) = new_stage_ids();
    let agent_execution_id = AgentExecutionId::new();
    let authority_id = format!("p091-retry-authority:{stage_id}");
    let stale_source_work_item_id = format!("auto-contract-output-retry:{stage_id}:stale");
    let normal_work_item_id = format!("p058-invoke:{stage_id}:2");
    let now = Utc::now();
    seed_run_at(&pool, idea_id, run_id, RunStatus::Running, "stage_test").await;
    rar_seed_stage(
        &pool, stage_id, run_id, "stage_test", StageStatus::Running, 1, None, None,
        Some("auto_contract_output_retry:docs_guardian"),
    )
    .await;
    insert_p091_authority_row(&pool, &authority_id, run_id, "stage_test", stage_id, "targeted_agent_retry", "active", Some(&stale_source_work_item_id)).await;
    rar_insert_completed_exec(&pool, agent_execution_id, stage_id, "proposal_implementation_auditor", "codex", "codex", "gpt-5.6", now).await;
    rar_enqueue_work(
        &pool,
        normal_work_item_id.clone(),
        WorkItemKind::InvokeAgent,
        run_id,
        "stage_test",
        WorkItemStatus::Running,
        1,
        serde_json::json!({
            "run_id":run_id.to_string(),"stage_id":"stage_test","stage_execution_id":stage_id.to_string(),
            "agent_id":"proposal_implementation_auditor","provider":"codex",
            "p058_claimed":{"agent_execution_id":agent_execution_id.to_string()}
        }),
        None,
        now,
    )
    .await;
    if has_source_claim {
        seed_completed_retry_output(&pool, run_id, stage_id, agent_execution_id, &normal_work_item_id, now).await;
    } else {
        seed_valid_output_facts(&pool, agent_execution_id, now).await;
    }

    test_recovery_service(&pool, 8).run_startup_repair().await.unwrap();
    let item = stored_work_item(&pool, &normal_work_item_id).await;
    if !has_source_claim {
        assert_eq!(item.status, WorkItemStatus::Pending);
        return;
    }
    assert_eq!(item.status, WorkItemStatus::Completed);
    let authority = retry_stage_execution_authorities::find_by_id(&pool, &authority_id).await.unwrap().unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
    assert_eq!(authority.terminal_reason.as_deref(), Some("stale_targeted_authority_superseded_by_normal_invoke"));
    let advance = work_items::find_by_id(&pool, &format!("advance-after-invoke:{normal_work_item_id}"))
        .await
        .unwrap()
        .expect("normal completion should enqueue post-invoke advance");
    assert_eq!(advance.status, WorkItemStatus::Pending);
    let advance_payload: serde_json::Value = serde_json::from_str(&advance.payload_json).unwrap();
    assert!(advance_payload.get("retry_authority_id").is_none());
    assert!(advance_payload.get("target_stage_execution_id").is_none());
}

#[tokio::test]
async fn terminal_targeted_advance_recovery_terminalizes_authority_and_clears_failure() {
    let pool = test_pool().await;
    let (idea_id, run_id, stage_id) = new_stage_ids();
    let authority_id = format!("p091-retry-authority:{stage_id}");
    let advance_id = format!("advance-after-invoke:auto-contract-output-retry:{stage_id}:source");
    seed_run_at(&pool, idea_id, run_id, RunStatus::Blocked, "stage_test").await;
    rar_seed_stage(
        &pool, stage_id, run_id, "stage_test", StageStatus::Blocked, 1, None, None,
        Some("auto_contract_output_retry:security_checker"),
    )
    .await;
    insert_p091_authority_row(&pool, &authority_id, run_id, "stage_test", stage_id, "targeted_agent_retry", "active", Some("auto-contract-output-retry:legacy")).await;
    rar_enqueue_work(
        &pool,
        advance_id.clone(),
        WorkItemKind::AdvanceRun,
        run_id,
        "stage_test",
        WorkItemStatus::Failed,
        1,
        serde_json::json!({
            "schema_version":"advance_run_payload.v1","run_id":run_id.to_string(),"stage_id":"stage_test",
            "target_stage_execution_id":stage_id.to_string(),"retry_authority_id":authority_id.clone(),
            "enqueue_reason":"post_invoke","reason":"invoke_agent_completed"
        }),
        Some(format!("advance_run_target_unexpected_terminal: target stage {stage_id} is blocked while authority {authority_id} is active")),
        Utc::now(),
    )
    .await;

    test_recovery_service(&pool, 8).run_startup_repair().await.unwrap();
    let authority = retry_stage_execution_authorities::find_by_id(&pool, &authority_id).await.unwrap().unwrap();
    assert_eq!(authority.authority_state, RetryAuthorityState::Terminalized);
    assert_eq!(authority.terminal_reason.as_deref(), Some("target_stage_terminal"));
    let item = stored_work_item(&pool, &advance_id).await;
    assert_eq!(item.status, WorkItemStatus::Completed);
    assert!(item.last_error.is_none());
}

#[tokio::test]
async fn test_retry_stage_creates_new_attempt_and_skips_old() {
    let pool = test_pool().await;
    let (idea_id, run_id, old_stage_exec_id) = new_stage_ids();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    rar_seed_stage(&pool, old_stage_exec_id, run_id, "flaky_stage", StageStatus::Failed, 1, None, None, None).await;

    fixture_command(&make_command_handler(pool.clone()), Command::RetryStage(retry_stage_command(run_id, "flaky_stage".into())))
        .await
        .unwrap();
    let old = stored_stage(&pool, old_stage_exec_id).await;
    assert_eq!(old.status, StageStatus::Skipped, "old stage execution must be settled as Skipped after retry");
    assert_eq!(old.settlement_kind, Some(StageSettlementKind::Skipped), "settlement_kind must be Skipped");

    let all_stages = stages::list_by_run(&pool, run_id).await.unwrap();
    let new_stage = all_stages
        .iter()
        .find(|s| s.stage_id == "flaky_stage" && s.attempt_number == 2)
        .expect("new stage execution with attempt_number=2 must exist after retry");
    assert_eq!(new_stage.status, StageStatus::Pending, "new stage execution must start as Pending");

    let updated_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(updated_run.status, RunStatus::Running, "stage retry must resume a blocked/failed run");
    assert_eq!(updated_run.current_state.as_deref(), Some("flaky_stage"), "stage retry must make the requested stage the active workflow state");
}

#[tokio::test]
async fn p091_targeted_advance_uses_explicit_stage_execution_under_sibling_pressure() {
    let pool = test_pool().await;
    let (idea_id, run_id, target_id) = new_stage_ids();
    let sibling_id = StageExecutionId::new();
    let now = Utc::now();
    rar_seed_workflow_run(&pool, idea_id, run_id, "state_6_implementation_approval").await;
    rar_seed_stage(&pool, target_id, run_id, "state_6_implementation_approval", StageStatus::Pending, 2, Some(now), Some("manual_gate"), None).await;
    rar_seed_stage(
        &pool, sibling_id, run_id, "state_6_implementation_approval", StageStatus::Pending, 3,
        Some(now + chrono::Duration::seconds(1)), Some("manual_gate"), None,
    )
    .await;
    rar_seed_active_authority(
        &pool, "p091-target-authority".into(), run_id, "state_6_implementation_approval", target_id,
        RetryAuthorityEntryKind::FullStageRetry, None, Some("advance-target"), None, now,
    )
    .await;

    let payload = p091_advance_payload(run_id, "state_6_implementation_approval", target_id, "p091-target-authority");
    make_retry_orchestrator(pool.clone(), 64).advance_run_from_payload(&payload).await.unwrap();
    assert_eq!(stored_stage(&pool, target_id).await.status, StageStatus::WaitingApproval);
    assert_eq!(stored_stage(&pool, sibling_id).await.status, StageStatus::Pending);
}

#[tokio::test]
async fn p091_completed_targeted_retry_advances_the_workflow() {
    let pool = test_pool().await;
    let (idea_id, run_id, target_id) = new_stage_ids();
    let now = Utc::now();
    rar_seed_workflow_run(&pool, idea_id, run_id, "state_6_implementation_approval").await;
    rar_seed_stage(&pool, target_id, run_id, "state_6_implementation_approval", StageStatus::Completed, 2, Some(now), Some("manual_gate"), None).await;
    let mut approval = make_approval(run_id, "state_6_implementation_approval", ApprovalDecision::Granted);
    approval.decided_at = Some(now);
    approvals::insert(&pool, &approval).await.unwrap();

    let authority_id = "p091-completed-target-authority";
    rar_seed_active_authority(
        &pool, authority_id.into(), run_id, "state_6_implementation_approval", target_id,
        RetryAuthorityEntryKind::FullStageRetry, None, Some("advance-completed-target"), Some("invoke-completed-target"), now,
    )
    .await;
    let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_value(&serde_json::json!({
        "schema_version":"advance_run_payload.v1","run_id":run_id.to_string(),
        "stage_id":"state_6_implementation_approval","target_stage_execution_id":target_id.to_string(),
        "retry_authority_id":authority_id,"source_stage_execution_id":target_id.to_string(),
        "source_invoke_work_item_id":"invoke-completed-target",
        "enqueue_reason":"post_invoke_completion","reason":"invoke_agent_completed"
    }))
    .unwrap();
    make_retry_orchestrator(pool.clone(), 64).advance_run_from_payload(&payload).await.unwrap();
    assert_eq!(
        runs::find_by_id(&pool, run_id).await.unwrap().unwrap().current_state.as_deref(),
        Some("state_7_implementation_started"),
        "a completed targeted retry must evaluate the workflow transition"
    );
    assert_eq!(
        retry_stage_execution_authorities::find_by_id(&pool, authority_id).await.unwrap().unwrap().authority_state,
        RetryAuthorityState::Terminalized
    );
}

async fn seed_p091_runtime_target_case(
    pool: &sqlx::PgPool,
    run_id: RunId,
    idea_id: IdeaId,
    target_id: StageExecutionId,
    stage_id: &str,
    status: StageStatus,
) {
    rar_seed_workflow_run(pool, idea_id, run_id, stage_id).await;
    rar_seed_stage(pool, target_id, run_id, stage_id, status, 1, None, None, None).await;
}

async fn insert_p091_authority_row(
    pool: &sqlx::PgPool,
    authority_id: &str,
    run_id: RunId,
    stage_id: &str,
    target_stage_execution_id: StageExecutionId,
    entry_kind: &str,
    authority_state: &str,
    source_invoke_work_item_id: Option<&str>,
) {
    let now = Utc::now().to_rfc3339();
    pg_test_support::execute!(
        pool,
        r#"INSERT INTO retry_stage_execution_authorities
           (id, run_id, stage_id, target_stage_execution_id, entry_kind,
            source_invoke_work_item_id, authority_state, created_at, updated_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"#,
        authority_id,
        run_id.to_string(),
        stage_id,
        target_stage_execution_id.to_string(),
        entry_kind,
        source_invoke_work_item_id,
        authority_state,
        &now,
        &now,
    );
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
    let orchestrator = make_retry_orchestrator(pool.clone(), 64);

    let err = orchestrator
        .advance_run_from_payload(&p091_advance_payload(RunId::new(), "implement", StageExecutionId::new(), "missing-authority"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("advance_run_target_missing"));

    let (payload_run, wrong_run_target) = (RunId::new(), StageExecutionId::new());
    seed_p091_runtime_target_case(&pool, payload_run, IdeaId::new(), StageExecutionId::new(), "implement", StageStatus::Pending).await;
    seed_p091_runtime_target_case(&pool, RunId::new(), IdeaId::new(), wrong_run_target, "implement", StageStatus::Pending).await;
    let err = orchestrator
        .advance_run_from_payload(&p091_advance_payload(payload_run, "implement", wrong_run_target, "missing-authority"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("advance_run_target_wrong_run"));

    let (wrong_stage_run, wrong_stage_target) = (RunId::new(), StageExecutionId::new());
    seed_p091_runtime_target_case(&pool, wrong_stage_run, IdeaId::new(), wrong_stage_target, "other_stage", StageStatus::Pending).await;
    let err = orchestrator
        .advance_run_from_payload(&p091_advance_payload(wrong_stage_run, "implement", wrong_stage_target, "missing-authority"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("advance_run_target_wrong_stage"));

    let (terminal_run, terminal_target) = (RunId::new(), StageExecutionId::new());
    seed_p091_runtime_target_case(&pool, terminal_run, IdeaId::new(), terminal_target, "implement", StageStatus::Completed).await;
    insert_p091_authority_row(&pool, "auth-terminal-active", terminal_run, "implement", terminal_target, "full_stage_retry", "active", None).await;
    orchestrator
        .advance_run_from_payload(&p091_advance_payload(terminal_run, "implement", terminal_target, "auth-terminal-active"))
        .await
        .unwrap();
    let terminal_auth = retry_stage_execution_authorities::find_by_id(&pool, "auth-terminal-active").await.unwrap().unwrap();
    assert_eq!(terminal_auth.authority_state, RetryAuthorityState::Terminalized);
    assert_eq!(terminal_auth.terminal_reason.as_deref(), Some("target_stage_terminal"));

    let (superseded_run, superseded_target) = (RunId::new(), StageExecutionId::new());
    seed_p091_runtime_target_case(&pool, superseded_run, IdeaId::new(), superseded_target, "implement", StageStatus::Pending).await;
    insert_p091_authority_row(&pool, "auth-superseded", superseded_run, "implement", superseded_target, "full_stage_retry", "superseded", None).await;
    orchestrator
        .advance_run_from_payload(&p091_advance_payload(superseded_run, "implement", superseded_target, "auth-superseded"))
        .await
        .unwrap();
    assert_eq!(stored_stage(&pool, superseded_target).await.status, StageStatus::Pending);

    let (mismatch_run, mismatch_target, auth_target) = (RunId::new(), StageExecutionId::new(), StageExecutionId::new());
    seed_p091_runtime_target_case(&pool, mismatch_run, IdeaId::new(), mismatch_target, "implement", StageStatus::Pending).await;
    rar_seed_stage(&pool, auth_target, mismatch_run, "implement", StageStatus::Pending, 1, None, None, None).await;
    insert_p091_authority_row(&pool, "auth-target-mismatch", mismatch_run, "implement", auth_target, "full_stage_retry", "active", None).await;
    let err = orchestrator
        .advance_run_from_payload(&p091_advance_payload(mismatch_run, "implement", mismatch_target, "auth-target-mismatch"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("advance_run_authority_target_mismatch"));
}

async fn seed_valid_output_facts(pool: &sqlx::PgPool, execution_id: AgentExecutionId, now: chrono::DateTime<Utc>) {
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(pool, &facts).await.unwrap();
}

async fn seed_completed_retry_output(
    pool: &sqlx::PgPool,
    run_id: RunId,
    stage_execution_id: StageExecutionId,
    agent_execution_id: AgentExecutionId,
    work_item_id: &str,
    now: chrono::DateTime<Utc>,
) {
    use domain::artifact_contracts::{ArtifactSourceGenerationClaim, ArtifactSourceGenerationClaimKey};
    use domain::mediation::OwnerKind;
    seed_valid_output_facts(pool, agent_execution_id, now).await;
    artifact_contracts::insert_source_generation_claim(
        pool,
        ArtifactSourceGenerationClaim {
            key: ArtifactSourceGenerationClaimKey {
                run_id,
                owner_kind: OwnerKind::StageExecution,
                owner_id: stage_execution_id.to_string(),
                stage_execution_id: Some(stage_execution_id),
                agent_execution_id,
                source_work_item_id: work_item_id.into(),
            },
            current_session_generation_id: None,
            claim_state: ArtifactSourceClaimState::Active,
            superseding_work_item_id: None,
            superseded_by_agent_execution_id: None,
            supersession_journal_id: None,
            superseded_at: None,
            closed_at: None,
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .unwrap();
}

async fn seed_p091_post_invoke_settlement_case(
    pool: &sqlx::PgPool,
    entry_kind: &str,
    should_fail: bool,
) -> (RunId, StageExecutionId, StageExecutionId, String) {
    let (idea_id, run_id, target_id) = new_stage_ids();
    let sibling_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let invoke_id = format!("invoke-{entry_kind}-{should_fail}-{target_id}");
    let now = Utc::now();
    rar_seed_workflow_run(pool, idea_id, run_id, "state_8_implementation_continued").await;
    rar_seed_stage(pool, target_id, run_id, "state_8_implementation_continued", StageStatus::Running, 2, Some(now), None, None).await;
    rar_seed_stage(
        pool, sibling_id, run_id, "state_8_implementation_continued", StageStatus::Pending, 3,
        Some(now + chrono::Duration::seconds(1)), None, None,
    )
    .await;
    insert_p091_authority_row(pool, "auth-post-invoke-e2e", run_id, "state_8_implementation_continued", target_id, entry_kind, "active", Some(&invoke_id)).await;

    let mut execution = make_agent_execution(target_id, if should_fail { AgentStatus::Failed } else { AgentStatus::Completed });
    execution.id = agent_execution_id;
    execution.agent_id = "code_writer".into();
    execution.provider = "junie".into();
    execution.completed_at = Some(now);
    agent_executions::insert(pool, &execution).await.unwrap();
    rar_enqueue_work(
        pool,
        invoke_id.clone(),
        WorkItemKind::InvokeAgent,
        run_id,
        "state_8_implementation_continued",
        WorkItemStatus::Running,
        1,
        serde_json::json!({
            "run_id":run_id.to_string(),"stage_id":"state_8_implementation_continued",
            "stage_execution_id":target_id.to_string(),"task_name":"continue_implementation",
            "agent_id":"code_writer","provider":"junie","task_index":0,"total_tasks":1,
            "target_stage_execution_id":target_id.to_string(),"retry_authority_id":"auth-post-invoke-e2e",
            "targeted_retry":{"retry_authority_id":"auth-post-invoke-e2e","source_agent_execution_id":agent_execution_id.to_string()},
            "p058_claimed":{"agent_execution_id":agent_execution_id.to_string()}
        }),
        None,
        now,
    )
    .await;
    if !should_fail {
        seed_completed_retry_output(pool, run_id, target_id, agent_execution_id, &invoke_id, now).await;
    }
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
            .find(|i| i.kind == WorkItemKind::AdvanceRun && i.status == WorkItemStatus::Pending)
            .expect("post-invoke AdvanceRun should be enqueued");
        let payload = domain::retry_authority::AdvanceRunPayloadV1::parse_json(&advance.payload_json).unwrap();
        assert_eq!(payload.target_stage_execution_id, Some(target_id), "{entry_kind}/{should_fail} must preserve target");
        make_retry_orchestrator(pool.clone(), 64).advance_run_from_payload(&payload).await.unwrap();
        assert_eq!(stored_stage(&pool, target_id).await.status, expected_status, "{entry_kind}/{should_fail} must settle intended target");
        assert_eq!(stored_stage(&pool, sibling_id).await.status, StageStatus::Pending, "{entry_kind}/{should_fail} must not settle sibling retry execution");
    }
}

async fn seed_p092_stranded_retry_payload_case(
    pool: &sqlx::PgPool,
) -> (RunId, StageExecutionId, StageExecutionId, String) {
    let (idea_id, run_id, target_id) = new_stage_ids();
    let stale_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();
    let invoke_id = format!("auto-contract-output-retry:{target_id}:old-agent");
    let now = Utc::now();
    seed_run_at(pool, idea_id, run_id, RunStatus::Running, "state_8_implementation_continued").await;
    rar_seed_stage(pool, target_id, run_id, "state_8_implementation_continued", StageStatus::Running, 2, None, None, None).await;
    rar_seed_stage(pool, stale_id, run_id, "state_8_implementation_continued", StageStatus::Failed, 1, None, None, None).await;
    let authority_id = format!("p091-retry-authority:{target_id}");
    insert_p091_authority_row(pool, &authority_id, run_id, "state_8_implementation_continued", target_id, "targeted_agent_retry", "active", Some(&invoke_id)).await;

    let mut execution = make_agent_execution(target_id, AgentStatus::Completed);
    execution.id = agent_execution_id;
    execution.agent_id = "code_writer".into();
    execution.provider = "junie".into();
    execution.completed_at = Some(now);
    agent_executions::insert(pool, &execution).await.unwrap();
    rar_enqueue_work(
        pool,
        invoke_id.clone(),
        WorkItemKind::InvokeAgent,
        run_id,
        "state_8_implementation_continued",
        WorkItemStatus::Running,
        1,
        serde_json::json!({
            "run_id":run_id.to_string(),"stage_id":"state_8_implementation_continued",
            "stage_execution_id":target_id.to_string(),"target_stage_execution_id":stale_id.to_string(),
            "source_stage_execution_id":stale_id.to_string(),"source_agent_execution_id":"old-agent",
            "source_work_item_id":"old-work-item","retry_authority_id":authority_id.clone(),
            "targeted_retry":{
                "retry_authority_id":authority_id,"source_stage_execution_id":stale_id.to_string(),
                "source_agent_execution_id":"old-agent","source_work_item_id":"old-work-item"
            },
            "p058_claimed":{"agent_execution_id":agent_execution_id.to_string()}
        }),
        None,
        now,
    )
    .await;
    seed_completed_retry_output(pool, run_id, target_id, agent_execution_id, &invoke_id, now).await;
    (run_id, target_id, stale_id, invoke_id)
}

async fn single_p092_event(
    pool: &sqlx::PgPool,
    run_id: RunId,
) -> domain::retry_authority::RetryPayloadRecoveryEvent {
    let events = retry_payload_recovery_events::list_by_run(pool, run_id).await.unwrap();
    assert_eq!(events.len(), 1);
    events.into_iter().next().unwrap()
}

async fn assert_p092_enforced_advance(
    pool: &sqlx::PgPool,
    run_id: RunId,
    target_id: StageExecutionId,
    invoke_id: &str,
    advance_msg: &str,
) {
    assert_eq!(stored_work_item(pool, invoke_id).await.status, WorkItemStatus::Completed);
    let advance = work_items::list_by_run(pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.kind == WorkItemKind::AdvanceRun && i.status == WorkItemStatus::Pending)
        .expect(advance_msg);
    let advance_payload = domain::retry_authority::AdvanceRunPayloadV1::parse_json(&advance.payload_json).unwrap();
    assert_eq!(advance_payload.target_stage_execution_id, Some(target_id));
    let event = single_p092_event(pool, run_id).await;
    assert_eq!(event.mode, "enforce");
    assert!(event.repaired);
}

async fn rar_update_p092_payload(
    pool: &sqlx::PgPool,
    invoke_id: &str,
    target_id: StageExecutionId,
    strip_source: bool,
) {
    let invoke = stored_work_item(pool, invoke_id).await;
    let mut payload: serde_json::Value = serde_json::from_str(&invoke.payload_json).unwrap();
    payload["target_stage_execution_id"] = serde_json::json!(target_id.to_string());
    if strip_source {
        let obj = payload.as_object_mut().unwrap();
        for key in ["source_stage_execution_id", "source_agent_execution_id", "source_work_item_id"] {
            obj.remove(key);
        }
    }
    sqlx::query("UPDATE work_items SET payload_json = $1 WHERE id = $2")
        .bind(serde_json::to_string(&payload).unwrap())
        .bind(invoke_id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn p092_startup_diagnostic_records_stranded_retry_and_skips_generic_requeue() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, _target_id, _stale_id, invoke_id) = seed_p092_stranded_retry_payload_case(&pool).await;
    test_recovery_service(&pool, 64).run_startup_repair().await.unwrap();
    assert_eq!(stored_work_item(&pool, &invoke_id).await.status, WorkItemStatus::Running);
    let event = single_p092_event(&pool, run_id).await;
    assert_eq!(event.mode, "diagnostic");
    assert_eq!(event.reason_code, "retry_payload_stale_target_stage_repaired");
    assert!(!event.repaired);
    assert_eq!(
        event.repaired_fields_json.as_ref().unwrap(),
        &serde_json::json!(["target_stage_execution_id", "source_stage_execution_id", "source_agent_execution_id", "source_work_item_id"])
    );
}

#[tokio::test]
async fn p082_retry_agent_execution_stale_rejection_writes_valid_r08_readback() {
    let pool = test_pool().await;
    let (idea_id, run_id, stale_stage_id) = new_stage_ids();
    let latest_stage_id = StageExecutionId::new();
    let now = Utc::now();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    rar_seed_stage(&pool, stale_stage_id, run_id, "review", StageStatus::Failed, 1, Some(now), None, None).await;
    rar_seed_stage(&pool, latest_stage_id, run_id, "review", StageStatus::Failed, 1, Some(now + chrono::Duration::seconds(1)), None, None).await;

    let mut stale_exec = make_agent_execution(stale_stage_id, AgentStatus::Failed);
    stale_exec.completed_at = Some(now);
    let stale_agent_id = stale_exec.id;
    agent_executions::insert(&pool, &stale_exec).await.unwrap();
    let latest_exec = make_agent_execution(latest_stage_id, AgentStatus::Failed);
    let latest_agent_id = latest_exec.id;
    agent_executions::insert(&pool, &latest_exec).await.unwrap();

    let err = fixture_command(
        &make_command_handler(pool.clone()),
        Command::RetryStage(RetryStageCmd {
            agent_execution_id: Some(stale_agent_id),
            ..retry_stage_command(run_id, "review".into())
        }),
    )
    .await
    .err().expect("stale targeted retry must be rejected before mutation");
    assert!(err.to_string().contains("stale stage execution"), "unexpected retry rejection: {err:#}");

    let row = sqlx::query(
        "SELECT payload_json, error FROM command_journal WHERE run_id = $1 AND command_type = 'RetryStage' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("retry command journal row");
    assert!(
        !row.get::<String, _>("payload_json").contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );
    let envelope = recovery_matrix::parse_command_journal_error_envelope(&row.get::<String, _>("error"))
        .expect("RetryAgentExecution rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R08"));
    assert_eq!(readback["recovery_reason_code"], serde_json::json!(recovery_matrix::REASON_VALID_IDENTIFIER_GUIDANCE));
    let guidance = &readback["recovery_retry_identifier_guidance"];
    assert_eq!(guidance["provided_identifier_kind"], serde_json::json!("unknown"));
    assert_eq!(guidance["expected_identifier_kind"], serde_json::json!("stage_execution_uuid"));
    assert_eq!(guidance["valid_identifier_examples"], serde_json::json!([latest_agent_id.to_string()]));
}

#[tokio::test]
async fn p092_startup_enforce_completes_stranded_retry_and_enqueues_targeted_advance() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) = seed_p092_stranded_retry_payload_case(&pool).await;
    test_recovery_service(&pool, 64).run_startup_repair().await.unwrap();
    let payload: serde_json::Value = serde_json::from_str(&stored_work_item(&pool, &invoke_id).await.payload_json).unwrap();
    assert_eq!(payload["target_stage_execution_id"], serde_json::json!(target_id.to_string()));
    assert!(payload.get("source_stage_execution_id").is_none());
    assert!(payload.get("source_agent_execution_id").is_none());
    assert!(payload.get("source_work_item_id").is_none());
    assert_p092_enforced_advance(&pool, run_id, target_id, &invoke_id, "P092 recovery should enqueue post-invoke AdvanceRun").await;
}

#[tokio::test]
async fn p092_live_helper_promotes_existing_diagnostic_row_idempotently() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _diagnostic = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) = seed_p092_stranded_retry_payload_case(&pool).await;
    let recovery = test_recovery_service(&pool, 64);
    recovery.run_p092_retry_payload_recovery_for_active_runs().await.unwrap();
    drop(_diagnostic);
    let _enforce = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    assert_eq!(recovery.run_p092_retry_payload_recovery_for_active_runs().await.unwrap(), 1);
    assert_p092_enforced_advance(&pool, run_id, target_id, &invoke_id, "live helper should enqueue post-invoke AdvanceRun").await;
}

#[tokio::test]
async fn p092_live_helper_honors_configured_batch_limit() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let _batch = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_BATCH_LIMIT", "1");
    let pool = test_pool().await;
    let (_, _, _, first_invoke_id) = seed_p092_stranded_retry_payload_case(&pool).await;
    let (_, _, _, second_invoke_id) = seed_p092_stranded_retry_payload_case(&pool).await;
    assert_eq!(test_recovery_service(&pool, 64).run_p092_retry_payload_recovery_for_active_runs().await.unwrap(), 1);
    let completed = [
        stored_work_item(&pool, &first_invoke_id).await.status,
        stored_work_item(&pool, &second_invoke_id).await.status,
    ]
    .into_iter()
    .filter(|s| *s == WorkItemStatus::Completed)
    .count();
    assert_eq!(completed, 1, "batch limit must cap repairs per live tick");
}

#[tokio::test]
async fn p092_live_helper_emits_source_provenance_reason_for_source_only_repair() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) = seed_p092_stranded_retry_payload_case(&pool).await;
    rar_update_p092_payload(&pool, &invoke_id, target_id, false).await;
    test_recovery_service(&pool, 64).run_p092_retry_payload_recovery_for_active_runs().await.unwrap();
    assert_eq!(single_p092_event(&pool, run_id).await.reason_code, "retry_payload_source_provenance_ignored_for_target");
}

#[tokio::test]
async fn p092_live_helper_emits_valid_recovery_reason_for_clean_stranded_retry() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "diagnostic");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "0");
    let pool = test_pool().await;
    let (run_id, target_id, _stale_id, invoke_id) = seed_p092_stranded_retry_payload_case(&pool).await;
    rar_update_p092_payload(&pool, &invoke_id, target_id, true).await;
    test_recovery_service(&pool, 64).run_p092_retry_payload_recovery_for_active_runs().await.unwrap();
    assert_eq!(single_p092_event(&pool, run_id).await.reason_code, "valid_retry_invoke_completion_recovered");
}

#[tokio::test]
async fn p092_live_helper_disabled_records_excluded_counter() {
    let _env_lock = P092_ENV_LOCK.lock().await;
    let _mode = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_MODE", "enforce");
    let _disabled = EnvVarRestore::set("CHAINWORKS_P092_RETRY_PAYLOAD_RECOVERY_DISABLED", "1");
    let pool = test_pool().await;
    let (run_id, _target_id, _stale_id, invoke_id) = seed_p092_stranded_retry_payload_case(&pool).await;
    assert_eq!(test_recovery_service(&pool, 64).run_p092_retry_payload_recovery_for_active_runs().await.unwrap(), 0);
    assert_eq!(stored_work_item(&pool, &invoke_id).await.status, WorkItemStatus::Running);
    let event = single_p092_event(&pool, run_id).await;
    assert_eq!(event.diagnostic_json.as_ref().unwrap()["excluded_total"], serde_json::json!(1));
    assert_eq!(event.diagnostic_json.as_ref().unwrap()["disabled"], serde_json::json!(1));
}
