async fn load_first_cancellation_settlement_entry(pool: &sqlx::PgPool, run_id: RunId) -> (Run, serde_json::Value) {
    let run = runs::find_by_id(pool, run_id).await.expect("load run").expect("run exists");
    let log: serde_json::Value = serde_json::from_str(run.cancellation_settlement_log.as_deref().expect("cancellation settlement log"))
        .expect("parse cancellation settlement log");
    let entry = log.as_array().and_then(|e| e.first()).cloned().expect("cancellation settlement entry");
    (run, entry)
}

#[allow(clippy::too_many_arguments)]
async fn enqueue_cancel_invoke_item(pool: &sqlx::PgPool, id: &str, run_id: RunId, stage_id: &str,
    status: db::work_item::WorkItemStatus, attempt_count: i64, payload: serde_json::Value, now: chrono::DateTime<Utc>,
) {
    let item = db::work_item::WorkItem { id: id.into(), kind: db::work_item::WorkItemKind::InvokeAgent,
        payload_json: payload.to_string(), status, run_id: Some(run_id), stage_id: Some(stage_id.into()), created_at: now, scheduled_at: now,
        attempt_count, last_error: None, };
    enqueue_history(pool, &item).await;
}

async fn seed_cancel_idea_and_run(pool: &sqlx::PgPool, status: RunStatus) -> (IdeaId, RunId) {
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(pool, &make_idea(idea_id)).await.expect("insert idea");
    runs::insert(pool, &make_run(run_id, idea_id, status)).await.expect("insert run");
    (idea_id, run_id)
}

fn cancel_run_cmd(run_id: RunId) -> Command {
    Command::CancelRun(domain::commands::CancelRunCmd { run_id, request_id: Some(uuid::Uuid::new_v4().to_string()) })
}

async fn rc_wait_cancelled(pool: &sqlx::PgPool, run_id: RunId, attempts: usize) -> Run {
    for _ in 0..attempts {
        let run = runs::find_by_id(pool, run_id).await.unwrap().unwrap();
        if run.status == RunStatus::Cancelled { return run; }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("run should finalize to cancelled");
}

/// Holds the provider's answer until the test lets it through.
struct HeldReplyAdapter { reply: ReplyAdapter, entered: Arc<tokio::sync::Notify>, release: Arc<tokio::sync::Notify>, }

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for HeldReplyAdapter {
    fn provider_name(&self) -> &str { "claude" }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        self.entered.notify_one(); self.release.notified().await;
        self.reply.execute(req).await
    }
}

/// An invocation whose provider turn is running and answers only after `answer`.
struct HeldTurn { run_id: RunId, stage_execution_id: StageExecutionId, agent_execution_id: AgentExecutionId, work_item_id: String,
    work_queue: WorkQueue, release: Arc<tokio::sync::Notify>, turn: tokio::task::JoinHandle<anyhow::Result<bool>>, _workspace: tempfile::TempDir, }

impl HeldTurn {
    async fn start(pool: &sqlx::PgPool, output: ApiOutput<'_>, body: &'static [u8]) -> Self {
        let workspace = tempfile::tempdir().unwrap();
        let (run_id, stage_execution_id, work_item_id) = seed_api_invocation(pool, &workspace.path().to_string_lossy(), ("state_impl", "worker"), Some(output),
            serde_json::json!({"session_reuse_scope": null}),).await;
        let name: &'static str = Box::leak(output.0.to_string().into_boxed_str());
        let (entered, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
        let adapter = HeldReplyAdapter { reply: ReplyAdapter { status: AgentStatus::Completed, transcript: "held answer", output: (name, body) },
            entered: entered.clone(), release: release.clone(), };
        let (work_queue, executor) = executor_and_queue(pool, Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(adapter) as Arc<dyn acp::adapters::AcpAdapter>])));
        let turn = tokio::spawn(async move { Box::pin(executor.process_next_item()).await });
        tokio::time::timeout(std::time::Duration::from_secs(20), entered.notified()).await.expect("the provider turn starts");
        let agent_execution_id = agent_executions::find_by_stage(pool, stage_execution_id).await.unwrap().pop().unwrap().id;
        Self { run_id, stage_execution_id, agent_execution_id, work_item_id, work_queue, release, turn, _workspace: workspace }
    }

    async fn answer(&mut self) -> anyhow::Result<bool> { self.release.notify_one(); (&mut self.turn).await.unwrap() }
}

fn rc_claim_key(run_id: RunId, stage_execution_id: StageExecutionId, agent_execution_id: AgentExecutionId, source_work_item_id: &str) -> domain::artifact_contracts::ArtifactSourceGenerationClaimKey {
    domain::artifact_contracts::ArtifactSourceGenerationClaimKey { run_id, owner_kind: domain::mediation::OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(), stage_execution_id: Some(stage_execution_id),
        agent_execution_id, source_work_item_id: source_work_item_id.into(), }
}

async fn rc_settlement_entries(pool: &sqlx::PgPool, run_id: RunId) -> (Run, serde_json::Value) {
    let run = runs::find_by_id(pool, run_id).await.unwrap().unwrap();
    let entries: serde_json::Value = serde_json::from_str(run.cancellation_settlement_log.as_deref().expect("settlement log")).unwrap();
    (run, entries)
}

async fn rc_readbacks(pool: &sqlx::PgPool, run_id: RunId) -> Vec<serde_json::Value> {
    db::repos::p082_recovery_matrix::readbacks_for_run(pool, run_id).await.expect("readbacks_for_run")
}

#[tokio::test]
async fn test_cancel_run_phase1_cancels_agent_executions_and_running_work_items() {
    let pool = test_pool().await; let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    stages::insert(&pool, &make_stage(stage_exec_id, run_id, StageStatus::Running)).await.unwrap();
    let approval = make_approval(run_id, "stage_test", ApprovalDecision::Requested);
    approvals::insert(&pool, &approval).await.unwrap();
    agent_executions::insert(&pool, &make_agent_execution(stage_exec_id, AgentStatus::Running)).await.unwrap();
    enqueue_cancel_invoke_item(&pool, "running-item", run_id, "stage_test", db::work_item::WorkItemStatus::Running, 1, serde_json::json!({}), Utc::now()).await;
    fixture_command(&make_command_handler(pool.clone()), cancel_run_cmd(run_id)).await.unwrap();
    let (run, entries) = rc_settlement_entries(&pool, run_id).await; let readback = &entries[0]["p082_recovery_matrix_readback"];
    assert_eq!(
        (run.status, run.cancellation_requested_at.is_some(), entries.as_array().unwrap().len(),
            entries[0]["session_close_succeeded"].is_null(), readback["scenario_id"].as_str(), readback["recovery_reason_code"].as_str(),),
        (RunStatus::Cancelling, true, 1, true, Some("P082-R12"), Some("cancel_pending_approval_expired")));
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap();
    let approval_after = stored_approval(&pool, approval.id).await;
    assert_eq!(
        (executions[0].status.clone(), executions[0].completed_at.is_some(),
            work_items::list_by_run(&pool, run_id).await.unwrap()[0].status.clone(), stored_stage(&pool, stage_exec_id).await.status,
            approval_after.decision, approval_after.comment.as_deref(), approvals::list_pending(&pool).await.unwrap().is_empty(),),
        (AgentStatus::Cancelled, true, db::work_item::WorkItemStatus::Cancelled, StageStatus::Failed, ApprovalDecision::Expired, Some("run_cancelled"), true,)
    );
}

#[tokio::test]
async fn test_cancel_run_marks_active_continuations_cancelling() {
    let pool = test_pool().await; let (idea_id, run_id, stage_exec_id) = new_stage_ids(); let agent_execution_id = AgentExecutionId::new();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    stages::insert(&pool, &make_stage(stage_exec_id, run_id, StageStatus::Running)).await.unwrap();
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Completed);
    execution.id = agent_execution_id;
    agent_executions::insert(&pool, &execution).await.unwrap();
    let now = Utc::now().to_rfc3339();
    for status in ["accepted", "queued", "starting"] {
        pg_test_support::execute!(&pool,
            r#"INSERT INTO agent_work_continuations
               (id, run_id, stage_execution_id, agent_execution_id, mode, trigger_kind, status,
                idempotency_scope, idempotency_key, request_fingerprint_sha256, created_at, updated_at)
               VALUES ($1, $2, $3, $4, 'live_handle_continuation', 'operator_mcp', $5, $6, $7,
                       'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', $8, $8)"#,
            format!("cont-{status}"), run_id.to_string(), stage_exec_id.to_string(),
            agent_execution_id.to_string(), status, format!("scope-{status}"), format!("key-{status}"), &now,);
    }
    fixture_command(&make_command_handler(pool.clone()), cancel_run_cmd(run_id)).await.unwrap();
    let rows = sqlx::query("SELECT id, status, failure_reason FROM agent_work_continuations ORDER BY id").fetch_all(&pool).await.unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(row.get::<String, _>("status"), "cancelling", "active continuation {} must be marked cancelling before provider send", row.get::<String, _>("id"));
        assert_eq!(row.get::<Option<String>, _>("failure_reason").as_deref(), Some("run_cancel_requested"));
    }
}

#[tokio::test]
async fn test_invoke_agent_uses_stage_execution_id_as_owner_execution_lineage() {
    let pool = test_pool().await; let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "owner_branch_stage".into();
    stages::insert(&pool, &stage).await.unwrap();
    let owner_key = engine::session::fingerprint::invocation_owner_key(&engine::session::fingerprint::InvocationOwnerKeyInput {
        run_id: &run_id.to_string(), agent_id: "worker", stage_lineage_id: "owner_branch_stage",
        task_name: "owner_branch_stage", owner_execution_lineage_id: &stage_exec_id.to_string(), });
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Running);
    execution.owner_execution_lineage_id = Some(stage_exec_id.to_string());
    execution.invocation_owner_key = Some(owner_key.clone());
    agent_executions::insert(&pool, &execution).await.unwrap();
    let found = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap().into_iter().next().expect("agent execution");
    assert_eq!((found.owner_execution_lineage_id.as_deref(), found.invocation_owner_key.as_deref(), owner_key.ends_with(stage_exec_id.to_string().as_str())),
        (Some(stage_exec_id.to_string().as_str()), Some(owner_key.as_str()), true));
}

#[tokio::test]
async fn test_cancel_run_eventually_finalizes_to_cancelled() {
    let pool = test_pool().await; let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    stages::insert(&pool, &make_stage(stage_exec_id, run_id, StageStatus::Running)).await.unwrap();
    agent_executions::insert(&pool, &make_agent_execution(stage_exec_id, AgentStatus::Running)).await.unwrap();
    fixture_command(&make_command_handler(pool.clone()), cancel_run_cmd(run_id)).await.unwrap();
    let run = rc_wait_cancelled(&pool, run_id, 20).await;
    assert!(run.cancellation_settled_at.is_some());
    let entries: serde_json::Value = serde_json::from_str(run.cancellation_settlement_log.as_deref().expect("settlement log")).unwrap();
    assert_eq!(entries[0]["session_close_attempted"], serde_json::json!(false));
}

#[cfg(unix)]
#[tokio::test]
async fn test_cancel_run_finalize_closes_live_session_via_runtime_manager() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap(); let workspace = tmp.path().canonicalize().unwrap();
    let workspace_root = workspace.to_string_lossy().into_owned();
    let acp = acp_session::runtime(&workspace.join("acp_cancel_fixture.py"),
        r#"msg = recv()
reply(msg, {"protocolVersion": 1})
msg = recv()
session_id = "cancel-engine-session"
reply(msg, {"sessionId": session_id})
msg = recv()
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"<<<CHAINWORKS_OUTPUT:prime>>>{\"status\":\"ready\"}<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
finish_prompt(msg, session_id)
msg = recv()
if msg.get("method") != "session/close":
    sys.exit(1)
sys.exit(0)
"#,
    );
    let (run_id, stage_exec_id, _) = seed_api_invocation(&pool, &workspace_root, ("stage_test", "reuse-agent"), Some(("prime", "prime_v1", &["status"])),
        serde_json::json!({"session_reuse_scope": "same_agent_family_within_run", "session_family_id": "proposal-loop"}),).await;
    let (events, work_queue, orchestrator) = runtime_parts(&pool);
    let executor = BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp.clone(), events.clone());
    assert!(process_due_item(&executor).await.unwrap());
    assert_eq!(accepted_record(&pool, run_id, "prime").await, Some(serde_json::json!({"status": "ready"})));
    let lineage = sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop").await.unwrap().expect("lineage should exist after priming session");
    let generation = sessions::find_active_generation(&pool, &lineage.id).await.unwrap().expect("active generation should exist after priming session");
    agent_executions::insert(&pool, &AgentExecution { agent_id: "reuse-agent".into(), owner_execution_lineage_id: Some(stage_exec_id.to_string()),
        session_lineage_id: Some(lineage.id.clone()), session_generation_id: Some(generation.id.clone()),
        invocation_owner_key: Some(generation.invocation_owner_key.clone()), session_reuse_scope: Some("same_agent_family_within_run".into()),
        session_family_id: Some("proposal-loop".into()), session_reuse_disposition: Some("reused".into()),
        model: crate::test_records::agent_execution().model, ..crate::test_records::test_execution(Some(stage_exec_id)) }).await.unwrap();
    stages::update_status(&pool, stage_exec_id, StageStatus::Running).await.unwrap();
    let handler = Arc::new(CommandHandler::new_with_acp(pool.clone(), events, work_queue.clone(), acp.clone()));
    fixture_command(&handler, cancel_run_cmd(run_id)).await.unwrap();
    let run = rc_wait_cancelled(&pool, run_id, 25).await;
    let entries: serde_json::Value = serde_json::from_str(run.cancellation_settlement_log.as_deref().expect("settlement log")).unwrap();
    assert_eq!((&entries[0]["session_close_attempted"], &entries[0]["session_close_succeeded"]), (&serde_json::json!(true), &serde_json::json!(true)));
    let action_id = entries[0].get("action_id").and_then(|v| v.as_str());
    let p082_readback = entries[0].get("p082_recovery_matrix_readback").expect("P082-R11 readback after cancellation finalization");
    assert_eq!(p082_readback.get("source_identifier").and_then(|v| v.as_str()), action_id, "P082-R11 finalized cancellation readback must preserve the approved action identity");
    assert!(
        rc_readbacks(&pool, run_id).await.iter().any(|row| {
            row.get("scenario_id").and_then(|v| v.as_str()) == Some("P082-R11")
                && row.get("recovery_projection_integrity").and_then(|v| v.as_str()) == Some("valid")
                && row.get("source_identifier").and_then(|v| v.as_str()) == action_id }),
        "P082-R11 finalized cancellation readback must project as valid through the shared accessor");
    assert!(acp.close_session(&generation.id).await.is_err(), "session should already be closed by cancellation finalization");
}

#[tokio::test]
async fn p082_cancel_run_with_unresolved_side_effect_stays_cancelling_until_reconciled() {
    let pool = test_pool().await; let now = Utc::now(); let (_idea_id, run_id) = seed_cancel_idea_and_run(&pool, RunStatus::Running).await;
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running)).await.expect("insert stage");
    agent_executions::insert(&pool, &make_agent_execution(stage_id, AgentStatus::Running)).await.expect("insert running agent execution");
    side_effects::insert(&pool, &make_p091_side_effect(run_id, stage_id)).await.expect("insert unresolved side effect");
    engine::cancellation::begin_settlement(&pool, run_id, now).await.expect("begin settlement");
    let (run, entry) = load_first_cancellation_settlement_entry(&pool, run_id).await;
    assert_eq!(run.status, RunStatus::Cancelling, "P082-R13: unresolved side effects keep cancellation in cancelling until reconciliation");
    let readback = entry.get("p082_recovery_matrix_readback").expect("P082 cancellation readback");
    let action_id = entry.get("action_id").and_then(|v| v.as_str()).expect("P082 cancellation settlement action_id");
    assert!(action_id.starts_with(&format!("cancellation_settlement:{run_id}:")), "P082-R13 action_id must tie readback to runs.cancellation_settlement_log.action_id");
    assert_eq!(
        (readback["source_identifier"].as_str(), readback["scenario_id"].as_str(), readback["recovery_reason_code"].as_str(), readback["recovery_side_effect_blocking_status"].as_str()),
        (Some(action_id), Some("P082-R13"), Some(domain::recovery_matrix::REASON_CANCEL_SIDE_EFFECT_RECONCILIATION_REQUIRED), Some("unresolved_side_effect_entries")),
        "P082-R13 readback must persist durable reason code and side-effect hold");
}

#[tokio::test]
async fn p082_r11_begin_settlement_persists_readback_without_running_agent_execution() {
    let pool = test_pool().await; let now = Utc::now(); let (_idea_id, run_id) = seed_cancel_idea_and_run(&pool, RunStatus::Running).await;
    let stage_id = StageExecutionId::new(); let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.stage_id = "state_impl".into();
    stages::insert(&pool, &stage).await.expect("insert stage");
    enqueue_cancel_invoke_item(&pool, "p082-r11-running-invoke-no-agent-exec", run_id, "state_impl",
        db::work_item::WorkItemStatus::Running, 1,
        serde_json::json!({ "run_id": run_id.to_string(), "stage_id": "state_impl", "stage_execution_id": stage_id.to_string(), "agent_id": "worker" }), now,
    ).await;
    engine::cancellation::begin_settlement(&pool, run_id, now).await.expect("begin settlement");
    let (_run, entry) = load_first_cancellation_settlement_entry(&pool, run_id).await; let synthetic_id = format!("p082-cancellation-readback:{run_id}");
    let readback = entry.get("p082_recovery_matrix_readback").expect("P082 cancellation readback");
    assert_eq!(
        (entry.get("agent_execution_id").and_then(|v| v.as_str()), readback.get("scenario_id").and_then(|v| v.as_str()), readback.get("source_identifier").and_then(|v| v.as_str())),
        (Some(synthetic_id.as_str()), Some("P082-R11"), entry.get("action_id").and_then(|v| v.as_str())),
        "P082-R11: cancellation without a running agent_execution must persist synthetic readback with settlement action identity");
    assert!(
        rc_readbacks(&pool, run_id).await.iter().any(|row| {
            row.get("scenario_id").and_then(|v| v.as_str()) == Some("P082-R11")
                && row.get("recovery_projection_integrity").and_then(|v| v.as_str()) == Some("valid") }),
        "P082-R11 synthetic cancellation entry must project through the shared accessor");
}

#[tokio::test]
async fn p082_r14_begin_settlement_persists_startup_repair_summary() {
    let pool = test_pool().await; let now = Utc::now(); let (_idea_id, run_id) = seed_cancel_idea_and_run(&pool, RunStatus::Running).await;
    let source_work_item_id = "p082-r14-active-work";
    enqueue_cancel_invoke_item(&pool, source_work_item_id, run_id, "state_impl", db::work_item::WorkItemStatus::Pending, 0,
        serde_json::json!({ "run_id": run_id.to_string(), "stage_id": "state_impl", "stage_execution_id": StageExecutionId::new().to_string() }), now,
    ).await;
    let repair_id = format!("p082-requeue:cj-r14:{source_work_item_id}:1");
    let notes = serde_json::json!({ "source_work_item_id": source_work_item_id, "source_command_journal_id": "cj-r14",
        "requeue_generation": 1, "max_requeue_generation": 1, "stale_after_ms": 60000,
        "stale_cutoff": now.to_rfc3339(), "xcode_required": false, "backpressure_scope": "run"
    }).to_string();
    startup_repairs::record(&pool, &repair_id, &run_id.to_string(), "startup_requeue", now, Some(&notes)).await.expect("record startup repair");
    engine::cancellation::begin_settlement(&pool, run_id, now).await.expect("begin settlement");
    let (_run, entry) = load_first_cancellation_settlement_entry(&pool, run_id).await;
    let readback = entry.get("p082_recovery_matrix_readback").expect("P082 cancellation readback");
    let action_id = entry.get("action_id").and_then(|v| v.as_str()).expect("P082 cancellation settlement action_id");
    assert_eq!(
        (readback["source_identifier"].as_str(), readback["scenario_id"].as_str(), readback["recovery_reason_code"].as_str(),
            readback["recovery_startup_repair_summary"]["source_work_item_id"].as_str(),
            readback["recovery_startup_repair_summary"]["startup_repair_id"].as_str(),),
        (Some(action_id), Some("P082-R14"), Some(domain::recovery_matrix::REASON_CANCEL_STARTUP_REPAIR_CONVERGED),
            Some(source_work_item_id), Some(repair_id.as_str()),),
        "active startup repair must converge through P082-R14 with durable reason and summary");
}

#[tokio::test]
async fn p082_r17_cancelled_late_output_is_refused_without_active_mutation() {
    let pool = test_pool().await;
    let mut held = HeldTurn::start(&pool, PREPUSH_REPORT, br#"{"status":"PASS","summary":"late cancelled output"}"#).await; let run_id = held.run_id;
    let mut earlier = make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
    earlier.stage_id = "state_prepush".into();
    stages::insert(&pool, &earlier).await.unwrap();
    let accepted = serde_json::json!({"status": "PASS", "summary": "accepted before the cancellation"});
    accept_contract_record(&pool, run_id, earlier.id, (PREPUSH_REPORT.0, PREPUSH_REPORT.1), &accepted.to_string()).await;
    let active = async || {
        let projection = artifact_contracts::find_run_state_projection(&pool, run_id).await.unwrap().expect("active projection");
        let generation: String = sqlx::query_scalar("SELECT generation_id FROM active_artifact_contracts WHERE run_id = $1 AND contract_id = $2")
            .bind(run_id.to_string()).bind(PREPUSH_REPORT.1).fetch_one(&pool).await.unwrap();
        (generation, projection.run_state_json.pointer("/active_artifacts/prepush_review_v1").cloned().expect("run-state active contract"),
            projection.active_index_json.pointer("/contracts/prepush_review_v1").cloned().expect("active-index contract"),
            accepted_record(&pool, run_id, PREPUSH_REPORT.0).await, db::repos::workflow_outputs::current_generation(&pool, run_id).await.unwrap(),
            artifacts::list_by_run(&pool, run_id).await.unwrap().len()) };
    let before = active().await;
    assert_eq!(before.3, Some(accepted));
    fixture_command(&make_command_handler(pool.clone()), cancel_run_cmd(run_id)).await.unwrap();
    let answer = held.answer().await;
    assert!(answer.is_ok(), "a refused late answer is not a provider failure: {answer:?}");
    assert_eq!(active().await, before, "P082-R17 late output must not replace active truth or add a record");
    assert_eq!(rc_wait_cancelled(&pool, run_id, 50).await.status, RunStatus::Cancelled);
    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    let side_effect_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM side_effects WHERE run_id = $1").bind(run_id.to_string()).fetch_one(&pool).await.expect("side effect count");
    assert_eq!(
        (stored_agent_execution(&pool, held.agent_execution_id).await.status, items.iter().find(|item| item.id == held.work_item_id).unwrap().status.clone(),
            items.iter().filter(|item| item.kind == WorkItemKind::InvokeAgent).count(), items.iter().any(|item| item.kind == WorkItemKind::AdvanceRun && item.status == WorkItemStatus::Pending),
            agent_execution_runtime_facts::find_by_execution_id(&pool, held.agent_execution_id).await.unwrap().is_some_and(|facts| facts.valid_required_outputs),
            retry_stage_execution_authorities::list_by_run(&pool, run_id).await.expect("retry authorities").is_empty(), side_effect_count,),
        (AgentStatus::Cancelled, WorkItemStatus::Cancelled, 1, false, false, true, 0),
        "P082-R17 must settle the cancelled turn without valid outputs, retry authority or side effects");
}

#[tokio::test]
async fn p082_successful_import_then_complete_accepts_closed_claim_and_enqueues_advance() { assert_successful_import_respects_host_fence(false).await; }

#[tokio::test]
async fn host_interruption_rejects_completed_result_before_acceptance() { assert_successful_import_respects_host_fence(true).await; }

async fn assert_successful_import_respects_host_fence(host_fenced: bool) {
    use domain::agent::ArtifactSourceClaimState;
    let pool = test_pool().await;
    let mut held = HeldTurn::start(&pool, SELF_ASSESSMENT, br#"{"implementation_complete":true,"verification_green":true,"remaining_code_tasks":[],"handoff_tasks":[],"known_risks":[],"tests_run":["focused regression"],"docs_impacted":[]}"#).await;
    let (now, run_id, stage_execution_id, agent_execution_id) = (Utc::now(), held.run_id, held.stage_execution_id, held.agent_execution_id);
    let work_item_id = held.work_item_id.clone();
    let claim_key = rc_claim_key(run_id, stage_execution_id, agent_execution_id, &work_item_id);
    if host_fenced {
        scheduler::insert_host_interruption_epoch(&pool, &scheduler::HostInterruptionEpoch {
            id: "import-fence".into(), kind: "system_sleep".into(), started_at: now, ended_at: Some(now),
            monotonic_gap_ms: None, wall_clock_gap_ms: None, details_json: None, created_at: now, }).await.unwrap();
        scheduler::insert_host_interruption_affected_execution(&pool, &scheduler::HostInterruptionAffectedExecution {
            epoch_id: "import-fence".into(), agent_execution_id: agent_execution_id.to_string(),
            run_id: Some(run_id.to_string()), stage_execution_id: stage_execution_id.to_string(),
            provider_family: Some("claude".into()), action: "requeue".into(), previous_status: "running".into(),
            settlement_status: "cleanup_pending".into(), cleanup_status: "pending".into(),
            quota_budget_effect: "not_consumed".into(), retry_enqueued_at: None, created_at: now, }).await.unwrap();
    }
    let answered = held.answer().await;
    if host_fenced {
        assert!(answered.is_ok(), "the interrupted turn is requeued, not failed: {answered:?}");
        assert_eq!(
            (artifact_contracts::load_source_generation_claim(&pool, &claim_key).await.unwrap().unwrap().claim_state,
                stored_agent_execution(&pool, agent_execution_id).await.status,
                pg_test_support::scalar!(i64; &pool, "SELECT COUNT(*) FROM artifact_contract_generations WHERE run_id = $1", run_id.to_string()),
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM artifacts WHERE run_id = $1").bind(run_id.to_string()).fetch_one(&pool).await.unwrap(),
                agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id).await.unwrap().is_some_and(|facts| facts.valid_required_outputs),
                work_items::list_by_run(&pool, run_id).await.unwrap().len(), accepted_record(&pool, run_id, SELF_ASSESSMENT.0).await,),
            (ArtifactSourceClaimState::Active, AgentStatus::Running, 0, 0, false, 1, None));
        return;
    }
    assert!(answered.expect("accept the declared output"));
    assert_eq!(stored_agent_execution(&pool, agent_execution_id).await.status, AgentStatus::Completed, "accepted output and terminal execution must commit together before host can claim it");
    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id).await.expect("runtime facts query").expect("runtime facts");
    let claim = artifact_contracts::load_source_generation_claim(&pool, &claim_key).await.expect("load source claim").expect("source claim");
    assert_eq!((facts.output_settlement, facts.valid_required_outputs, claim.claim_state),
        (AgentOutputSettlement::ValidOutputsFromCompletedExecution, true, ArtifactSourceClaimState::Closed));
    let later_host = engine::host_interruption::HostInterruptionService::new(pool.clone(), held.work_queue.clone())
        .record_and_requeue(engine::host_interruption::HostInterruptionEvent {
            kind: engine::host_interruption::HostInterruptionKind::SystemSleep, started_at: now, ended_at: Some(Utc::now()),
            monotonic_gap_ms: None, wall_clock_gap_ms: None, details_json: None, }).await.unwrap();
    assert_eq!(later_host.affected_executions, 0, "committed import wins before host capture");
    let agent_status: String = sqlx::query_scalar("SELECT status FROM agent_executions WHERE id = $1").bind(agent_execution_id.to_string()).fetch_one(&pool).await.expect("agent status");
    let advance = work_items::find_by_id(&pool, &format!("advance-after-invoke:{work_item_id}")).await.expect("post-invoke advance query").expect("post-invoke AdvanceRun");
    assert_eq!(
        (work_items::find_by_id(&pool, &work_item_id).await.expect("work item query").expect("work item").status, agent_status, advance.kind, advance.status,),
        (db::work_item::WorkItemStatus::Completed, AgentStatus::Completed.to_string(), db::work_item::WorkItemKind::AdvanceRun, db::work_item::WorkItemStatus::Pending)
    );
}

#[tokio::test]
async fn p082_release_side_effect_retry_block_metric_uses_durable_status_label() {
    let pool = test_pool().await; let now = Utc::now(); let (_idea_id, run_id) = seed_cancel_idea_and_run(&pool, RunStatus::Running).await;
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running)).await.expect("insert stage");
    let mut effect = make_p091_side_effect(run_id, stage_id);
    effect.status = SideEffectStatus::Prepared;
    effect.created_at = now;
    effect.updated_at = now;
    side_effects::insert(&pool, &effect).await.expect("insert unresolved side effect");
    let before = db::metrics::get_counter_with_label("p082_release_side_effect_retry_block_total", "prepared:release_retry");
    assert!(engine::side_effects::run_unresolved_effects_preflight(&pool, &run_id, "release_retry").await.is_err(), "unresolved side effect must block release retry");
    assert_eq!(db::metrics::get_counter_with_label("p082_release_side_effect_retry_block_total", "prepared:release_retry"), before + 1, "P082 metric label must use durable side_effects.status, not reconciliation reason");
    assert_eq!(db::metrics::get_counter_with_label("p082_release_side_effect_retry_block_total", "unresolved_prepared:release_retry"), 0, "P082 metric must not use ReconciliationBlockReason labels");
}

#[tokio::test]
async fn p082_retry_agent_execution_side_effect_rejection_increments_mutation_rejected_metric() {
    let pool = test_pool().await; let now = Utc::now(); let (idea_id, run_id, stage_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.expect("insert idea");
    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("release".into());
    runs::insert(&pool, &run).await.expect("insert run");
    let mut stage = make_stage(stage_id, run_id, StageStatus::Completed);
    stage.stage_id = "release".into();
    stage.completed_at = Some(now);
    stages::insert(&pool, &stage).await.expect("insert stage");
    let mut execution = make_agent_execution(stage_id, AgentStatus::Failed);
    execution.agent_id = "release_agent".into();
    execution.completed_at = Some(now);
    let agent_execution_id = execution.id;
    agent_executions::insert(&pool, &execution).await.expect("insert failed agent execution");
    enqueue_cancel_invoke_item(&pool, &format!("source-invoke-{agent_execution_id}"), run_id, "release", WorkItemStatus::Completed, 1,
        serde_json::json!({ "run_id": run_id.to_string(), "stage_id": "release", "stage_execution_id": stage_id.to_string(),
            "agent_id": "release_agent", "prompt": "retry source", "p058_claimed": { "agent_execution_id": agent_execution_id.to_string() } }),
        now,
    ).await;
    let mut effect = make_p091_side_effect(run_id, stage_id);
    effect.agent_execution_id = Some(agent_execution_id);
    effect.status = SideEffectStatus::Prepared;
    side_effects::insert(&pool, &effect).await.expect("insert unresolved side effect");
    let label = format!("{}:RetryAgentExecution", recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION);
    let before = db::metrics::get_counter_with_label("p082_recovery_mutation_rejected_total", &label);
    let result = fixture_command(&make_command_handler(pool.clone()),
        Command::RetryStage(RetryStageCmd { agent_execution_id: Some(agent_execution_id), ..retry_stage_command(run_id, "release".into()) }),
    ).await;
    assert!(result.is_err(), "RetryAgentExecution must fail closed while unresolved side effects exist");
    assert_eq!(db::metrics::get_counter_with_label("p082_recovery_mutation_rejected_total", &label), before + 1, "P082: RetryAgentExecution side-effect rejection must emit mutation rejected metric");
    let row = sqlx::query(
        "SELECT result_status, payload_json, error FROM command_journal WHERE run_id = $1 AND command_type = 'RetryStage' ORDER BY created_at DESC LIMIT 1",
    ).bind(run_id.to_string()).fetch_one(&pool).await.expect("RetryAgentExecution side-effect rejection must leave a command journal row");
    assert_eq!(row.get::<String, _>("result_status"), "failed", "P082: RetryAgentExecution side-effect rejection must fail the command journal row");
    assert!(!row.get::<String, _>("payload_json").contains("p082_recovery_matrix_readback"), "P082 readback must not mutate command_journal.payload_json");
    let envelope = recovery_matrix::parse_command_journal_error_envelope(&row.get::<String, _>("error"))
        .expect("RetryAgentExecution side-effect rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!((&readback["scenario_id"], &readback["recovery_reason_code"], readback["recovery_side_effect_blocking_status"].is_null()),
        (&serde_json::json!("P082-R07"), &serde_json::json!(recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION), false));
    let stage_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM stage_executions WHERE run_id = $1").bind(run_id.to_string()).fetch_one(&pool).await.unwrap();
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!((stage_count, work_items.len(), work_items.iter().all(|i| !i.id.starts_with("p058-targeted-retry:"))), (1, 1, true));
}
