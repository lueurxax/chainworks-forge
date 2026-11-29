#[tokio::test]
async fn test_cancel_run_phase1_cancels_agent_executions_and_running_work_items() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(
        &pool,
        &make_stage(stage_exec_id, run_id, StageStatus::Running),
    )
    .await
    .unwrap();
    let approval = make_approval(run_id, "stage_test", ApprovalDecision::Requested);
    approvals::insert(&pool, &approval).await.unwrap();
    agent_executions::insert(
        &pool,
        &make_agent_execution(stage_exec_id, AgentStatus::Running),
    )
    .await
    .unwrap();

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "running-item".into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: "{}".into(),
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

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::CancelRun(domain::commands::CancelRunCmd {
                run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Cancelling);
    assert!(run.cancellation_requested_at.is_some());
    let log = run
        .cancellation_settlement_log
        .as_ref()
        .expect("settlement log");
    let entries: serde_json::Value = serde_json::from_str(log).unwrap();
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert!(entries[0]["session_close_succeeded"].is_null());

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions[0].status, AgentStatus::Cancelled);
    assert!(executions[0].completed_at.is_some());

    let items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(items[0].status, db::work_item::WorkItemStatus::Cancelled);

    let stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stage.status, StageStatus::Failed);

    let approval_after = approvals::find_by_id(&pool, approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(approval_after.decision, ApprovalDecision::Expired);
    assert_eq!(approval_after.comment.as_deref(), Some("run_cancelled"));
    assert!(approvals::list_pending(&pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn test_cancel_run_marks_active_continuations_cancelling() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(
        &pool,
        &make_stage(stage_exec_id, run_id, StageStatus::Running),
    )
    .await
    .unwrap();
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Completed);
    execution.id = agent_execution_id;
    agent_executions::insert(&pool, &execution).await.unwrap();

    let now = Utc::now().to_rfc3339();
    for status in ["accepted", "queued", "starting"] {
        sqlx::query(
            r#"INSERT INTO agent_work_continuations
               (id, run_id, stage_execution_id, agent_execution_id,
                mode, trigger_kind, status, idempotency_scope, idempotency_key,
                request_fingerprint_sha256, created_at, updated_at)
               VALUES (?1, ?2, ?3, ?4,
                       'live_handle_continuation', 'operator_mcp', ?5,
                       ?6, ?7,
                       'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
                       ?8, ?8)"#,
        )
        .bind(format!("cont-{status}"))
        .bind(run_id.to_string())
        .bind(stage_exec_id.to_string())
        .bind(agent_execution_id.to_string())
        .bind(status)
        .bind(format!("scope-{status}"))
        .bind(format!("key-{status}"))
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();
    }

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::CancelRun(domain::commands::CancelRunCmd {
                run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let rows =
        sqlx::query("SELECT id, status, failure_reason FROM agent_work_continuations ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(
            row.get::<String, _>("status"),
            "cancelling",
            "active continuation {} must be marked cancelling before provider send",
            row.get::<String, _>("id")
        );
        assert_eq!(
            row.get::<Option<String>, _>("failure_reason").as_deref(),
            Some("run_cancel_requested")
        );
    }
}

#[tokio::test]
async fn test_invoke_agent_uses_stage_execution_id_as_owner_execution_lineage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "owner_branch_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let owner_key = engine::session::fingerprint::invocation_owner_key(
        &engine::session::fingerprint::InvocationOwnerKeyInput {
            run_id: &run_id.to_string(),
            agent_id: "worker",
            stage_lineage_id: "owner_branch_stage",
            task_name: "owner_branch_stage",
            owner_execution_lineage_id: &stage_exec_id.to_string(),
        },
    );
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Running);
    execution.owner_execution_lineage_id = Some(stage_exec_id.to_string());
    execution.invocation_owner_key = Some(owner_key.clone());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let found = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("agent execution");

    assert_eq!(
        found.owner_execution_lineage_id.as_deref(),
        Some(stage_exec_id.to_string().as_str())
    );
    assert_eq!(
        found.invocation_owner_key.as_deref(),
        Some(owner_key.as_str())
    );
    assert!(owner_key.ends_with(stage_exec_id.to_string().as_str()));
}

#[tokio::test]
async fn test_cancel_run_eventually_finalizes_to_cancelled() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();
    stages::insert(
        &pool,
        &make_stage(stage_exec_id, run_id, StageStatus::Running),
    )
    .await
    .unwrap();
    agent_executions::insert(
        &pool,
        &make_agent_execution(stage_exec_id, AgentStatus::Running),
    )
    .await
    .unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::CancelRun(domain::commands::CancelRunCmd {
                run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let mut settled = None;
    for _ in 0..20 {
        let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
        if run.status == RunStatus::Cancelled {
            settled = Some(run);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let run = settled.expect("run should finalize to cancelled");
    assert!(run.cancellation_settled_at.is_some());
    let log = run
        .cancellation_settlement_log
        .as_ref()
        .expect("settlement log");
    let entries: serde_json::Value = serde_json::from_str(log).unwrap();
    assert_eq!(
        entries[0]["session_close_attempted"],
        serde_json::json!(false)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_cancel_run_finalize_closes_live_session_via_runtime_manager() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use std::os::unix::fs::PermissionsExt;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().canonicalize().unwrap();
    let workspace_root = workspace.to_string_lossy().into_owned();

    let meta_root = workspace.join(".chainworks");
    std::fs::create_dir(&meta_root).unwrap();
    let script = workspace.join("acp_cancel_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json
from pathlib import Path

def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n')
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        return None
    stripped = line.strip()
    if not stripped:
        return None
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})
msg = recv()
session_id = "cancel-engine-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})
msg = recv()
(Path(__file__).parent / ".chainworks/prime.json").write_text('{"status":"ready"}')
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})
msg = recv()
if msg.get("method") != "session/close":
    sys.exit(1)
sys.exit(0)
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-cancel".into(),
            workflow_title: "Cancel Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root,
            chainworks_meta_root: Some(meta_root.to_string_lossy().into_owned()),
            started_at: Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();
    stages::insert(
        &pool,
        &make_stage(stage_exec_id, run_id, StageStatus::Running),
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
        work_queue.clone(),
        orchestrator,
        acp.clone(),
        events.clone(),
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("stage_test".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "stage_test",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "reuse-agent",
                "provider": "claude",
                "prompt": "prime session",
                "declared_outputs": [{
                    "output_name": "prime",
                    "target_path": meta_root.join("prime.json"),
                    "schema": {
                        "contract_id": "prime_v1", "format": "json", "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prime", "required_fields": ["status"]
                    }
                }],
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    assert!(process_due_item(&executor).await.unwrap());

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should exist after priming session");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist after priming session");

    let running_exec = AgentExecution {
        id: AgentExecutionId::new(),
        stage_execution_id: Some(stage_exec_id),
        agent_id: "reuse-agent".into(),
        provider: "claude".into(),
        started_at: Utc::now(),
        status: AgentStatus::Running,
        owner_execution_lineage_id: Some(stage_exec_id.to_string()),
        session_lineage_id: Some(lineage.id.clone()),
        session_generation_id: Some(generation.id.clone()),
        invocation_owner_key: Some(generation.invocation_owner_key.clone()),
        session_reuse_scope: Some("same_agent_family_within_run".into()),
        session_family_id: Some("proposal-loop".into()),
        session_reuse_disposition: Some("reused".into()),
        ..crate::test_records::agent_execution()
    };
    agent_executions::insert(&pool, &running_exec)
        .await
        .unwrap();
    stages::update_status(&pool, stage_exec_id, StageStatus::Running)
        .await
        .unwrap();

    let handler = Arc::new(CommandHandler::new_with_acp(
        pool.clone(),
        events,
        work_queue.clone(),
        acp.clone(),
    ));
    handler
        .handle(
            Command::CancelRun(domain::commands::CancelRunCmd {
                run_id,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let mut settled = None;
    for _ in 0..25 {
        let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
        if run.status == RunStatus::Cancelled {
            settled = Some(run);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let run = settled.expect("run should finalize to cancelled");
    let entries: serde_json::Value = serde_json::from_str(
        run.cancellation_settlement_log
            .as_deref()
            .expect("settlement log"),
    )
    .unwrap();
    assert_eq!(
        entries[0]["session_close_attempted"],
        serde_json::json!(true)
    );
    assert_eq!(
        entries[0]["session_close_succeeded"],
        serde_json::json!(true)
    );
    let p082_readback = entries[0]
        .get("p082_recovery_matrix_readback")
        .expect("P082-R11 readback after cancellation finalization");
    assert_eq!(
        p082_readback
            .get("source_identifier")
            .and_then(|value| value.as_str()),
        entries[0].get("action_id").and_then(|value| value.as_str()),
        "P082-R11 finalized cancellation readback must preserve the approved action identity"
    );

    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id)
        .await
        .expect("readbacks_for_run after cancellation finalization");
    assert!(
        readbacks.iter().any(|row| {
            row.get("scenario_id").and_then(|value| value.as_str()) == Some("P082-R11")
                && row
                    .get("recovery_projection_integrity")
                    .and_then(|value| value.as_str())
                    == Some("valid")
                && row
                    .get("source_identifier")
                    .and_then(|value| value.as_str())
                    == entries[0].get("action_id").and_then(|value| value.as_str())
        }),
        "P082-R11 finalized cancellation readback must project as valid through the shared accessor"
    );
    assert!(
        acp.close_session(&generation.id).await.is_err(),
        "session should already be closed by cancellation finalization"
    );
}

#[tokio::test]
async fn p082_cancel_run_with_unresolved_side_effect_stays_cancelling_until_reconciled() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .expect("insert run");
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .expect("insert stage");
    let agent_execution = make_agent_execution(stage_id, AgentStatus::Running);
    agent_executions::insert(&pool, &agent_execution)
        .await
        .expect("insert running agent execution");

    side_effects::insert(&pool, &make_p091_side_effect(run_id, stage_id))
        .await
        .expect("insert unresolved side effect");

    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin settlement");

    let run = runs::find_by_id(&pool, run_id)
        .await
        .expect("load run")
        .expect("run exists");
    assert_eq!(
        run.status,
        RunStatus::Cancelling,
        "P082-R13: unresolved side effects keep cancellation in cancelling until reconciliation"
    );

    let log: serde_json::Value = serde_json::from_str(
        run.cancellation_settlement_log
            .as_deref()
            .expect("cancellation settlement log"),
    )
    .expect("parse cancellation settlement log");
    let readback = log
        .as_array()
        .and_then(|entries| entries.first())
        .and_then(|entry| entry.get("p082_recovery_matrix_readback"))
        .expect("P082 cancellation readback");
    let entry = log
        .as_array()
        .and_then(|entries| entries.first())
        .expect("cancellation settlement entry");
    let action_id = entry
        .get("action_id")
        .and_then(|value| value.as_str())
        .expect("P082 cancellation settlement action_id");
    assert!(
        action_id.starts_with(&format!("cancellation_settlement:{run_id}:")),
        "P082-R13 action_id must tie readback to runs.cancellation_settlement_log.action_id"
    );
    assert_eq!(
        readback["source_identifier"], action_id,
        "P082-R13 source_identifier must use the settlement action identity"
    );
    assert_eq!(
        readback["scenario_id"], "P082-R13",
        "P082-R13 readback must be persisted for side-effect-held cancellation"
    );
    assert_eq!(
        readback["recovery_reason_code"],
        domain::recovery_matrix::REASON_CANCEL_SIDE_EFFECT_RECONCILIATION_REQUIRED,
        "P082-R13 reason code must be durable"
    );
    assert_eq!(
        readback["recovery_side_effect_blocking_status"], "unresolved_side_effect_entries",
        "P082-R13 readback must explain the side-effect hold"
    );
}

#[tokio::test]
async fn p082_r11_begin_settlement_persists_readback_without_running_agent_execution() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .expect("insert run");
    let stage_id = StageExecutionId::new();
    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.stage_id = "state_impl".into();
    stages::insert(&pool, &stage).await.expect("insert stage");

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: "p082-r11-running-invoke-no-agent-exec".into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_impl",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "worker"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_impl".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .expect("insert running invoke work item");

    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin settlement");

    let run = runs::find_by_id(&pool, run_id)
        .await
        .expect("load run")
        .expect("run exists");
    let log: serde_json::Value = serde_json::from_str(
        run.cancellation_settlement_log
            .as_deref()
            .expect("cancellation settlement log"),
    )
    .expect("parse cancellation settlement log");
    let entry = log
        .as_array()
        .and_then(|entries| entries.first())
        .expect("synthetic P082 cancellation entry");
    let synthetic_agent_execution_id = format!("p082-cancellation-readback:{run_id}");
    assert_eq!(
        entry
            .get("agent_execution_id")
            .and_then(|value| value.as_str()),
        Some(synthetic_agent_execution_id.as_str()),
        "P082-R11: cancellation without a running agent_execution must still persist a readback entry"
    );
    let readback = entry
        .get("p082_recovery_matrix_readback")
        .expect("P082 cancellation readback");
    assert_eq!(
        readback.get("scenario_id").and_then(|value| value.as_str()),
        Some("P082-R11"),
        "P082-R11 readback must be persisted for active invoke ownership without running agent_execution"
    );
    assert_eq!(
        readback
            .get("source_identifier")
            .and_then(|value| value.as_str()),
        entry.get("action_id").and_then(|value| value.as_str()),
        "P082-R11 synthetic readback must use the settlement action identity"
    );

    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id)
        .await
        .expect("readbacks_for_run");
    assert!(
        readbacks.iter().any(|row| {
            row.get("scenario_id").and_then(|value| value.as_str()) == Some("P082-R11")
                && row
                    .get("recovery_projection_integrity")
                    .and_then(|value| value.as_str())
                    == Some("valid")
        }),
        "P082-R11 synthetic cancellation entry must project through the shared accessor"
    );
}

#[tokio::test]
async fn p082_r14_begin_settlement_persists_startup_repair_summary() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .expect("insert run");

    let source_work_item_id = "p082-r14-active-work";
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: source_work_item_id.into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_impl",
                "stage_execution_id": StageExecutionId::new().to_string(),
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Pending,
            run_id: Some(run_id),
            stage_id: Some("state_impl".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .expect("insert active startup repair work item");

    let repair_id = format!("p082-requeue:cj-r14:{source_work_item_id}:1");
    let notes = serde_json::json!({
        "source_work_item_id": source_work_item_id,
        "source_command_journal_id": "cj-r14",
        "requeue_generation": 1,
        "max_requeue_generation": 1,
        "stale_after_ms": 60000,
        "stale_cutoff": now.to_rfc3339(),
        "xcode_required": false,
        "backpressure_scope": "run"
    })
    .to_string();
    startup_repairs::record(
        &pool,
        &repair_id,
        &run_id.to_string(),
        "startup_requeue",
        now,
        Some(&notes),
    )
    .await
    .expect("record startup repair");

    engine::cancellation::begin_settlement(&pool, run_id, now)
        .await
        .expect("begin settlement");

    let run = runs::find_by_id(&pool, run_id)
        .await
        .expect("load run")
        .expect("run exists");
    let log: serde_json::Value = serde_json::from_str(
        run.cancellation_settlement_log
            .as_deref()
            .expect("cancellation settlement log"),
    )
    .expect("parse cancellation settlement log");
    let readback = log
        .as_array()
        .and_then(|entries| entries.first())
        .and_then(|entry| entry.get("p082_recovery_matrix_readback"))
        .expect("P082 cancellation readback");
    let entry = log
        .as_array()
        .and_then(|entries| entries.first())
        .expect("cancellation settlement entry");
    let action_id = entry
        .get("action_id")
        .and_then(|value| value.as_str())
        .expect("P082 cancellation settlement action_id");
    assert_eq!(
        readback["source_identifier"], action_id,
        "P082-R14 source_identifier must use the settlement action identity"
    );
    assert_eq!(
        readback["scenario_id"], "P082-R14",
        "active startup repair must converge through P082-R14"
    );
    assert_eq!(
        readback["recovery_reason_code"],
        domain::recovery_matrix::REASON_CANCEL_STARTUP_REPAIR_CONVERGED,
        "P082-R14 reason code must be durable"
    );
    assert_eq!(
        readback["recovery_startup_repair_summary"]["source_work_item_id"], source_work_item_id,
        "P082-R14 must persist the startup repair source work item"
    );
    assert_eq!(
        readback["recovery_startup_repair_summary"]["startup_repair_id"], repair_id,
        "P082-R14 must persist the startup repair idempotency key"
    );
}

#[tokio::test]
async fn p082_r17_cancelled_late_output_import_path_quarantines_without_active_mutation() {
    use acp::AcpRuntimeManager;
    use domain::agent::ArtifactSourceClaimState;
    use domain::artifact_contracts::{
        ActiveArtifactGenerationInput, ArtifactSourceGenerationClaim,
        ArtifactSourceGenerationClaimKey,
    };
    use domain::mediation::OwnerKind;
    use engine::contracts::{CapturedOutput, DeclaredOutput};
    use engine::executor::BackgroundExecutor;
    use workflow::plan::OutputSchema;

    let pool = test_pool().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace_root = temp.path().join("workspace");
    let artifact_root = temp.path().join("artifacts");
    std::fs::create_dir_all(&workspace_root).expect("workspace root");
    std::fs::create_dir_all(&artifact_root).expect("artifact root");
    let output_path = artifact_root.join("review").join("prepush.json");
    std::fs::create_dir_all(output_path.parent().expect("output parent"))
        .expect("output parent dir");
    let output_bytes = br#"{"status":"PASS","summary":"late cancelled output"}"#.to_vec();
    std::fs::write(&output_path, &output_bytes).expect("write declared output");

    let now = Utc::now();
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.to_string_lossy().into_owned();
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.expect("insert run");
    runs::mark_cancelling(&pool, run_id, now)
        .await
        .expect("mark run cancelling");

    let stage_execution_id = StageExecutionId::new();
    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Running);
    stage.stage_id = "state_impl".into();
    stages::insert(&pool, &stage).await.expect("insert stage");

    let agent_execution_id = AgentExecutionId::new();
    sqlx::query(
        r#"INSERT INTO session_lineages
           (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
            active_generation_id, created_at, closed_at)
           VALUES ('session-r17', ?1, 'worker', 'session-r17', 'run', NULL,
                   'generation-cancelled', ?2, NULL)"#,
    )
    .bind(run_id.to_string())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .expect("insert R17 session lineage");
    sqlx::query(
        r#"INSERT INTO session_generations
           (id, lineage_id, generation, invocation_owner_key, provider_session_id,
            binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
            workspace_mode, runtime_provider, runtime_model, status, created_at)
           VALUES ('generation-cancelled', 'session-r17', 1, ?1, 'provider-r17',
                   'binding-r17', NULL, ?2, 'read_write', 'claude', 'opus',
                   'active', ?3)"#,
    )
    .bind(format!("{}:state_impl:worker", run_id))
    .bind(workspace_root.to_string_lossy().to_string())
    .bind(now.to_rfc3339())
    .execute(&pool)
    .await
    .expect("insert R17 session generation");

    let mut agent_execution = make_agent_execution(stage_execution_id, AgentStatus::Cancelled);
    agent_execution.id = agent_execution_id;
    agent_execution.agent_id = "worker".into();
    agent_execution.provider = "claude".into();
    agent_execution.completed_at = Some(now);
    agent_execution.session_lineage_id = Some("session-r17".into());
    agent_execution.session_generation_id = Some("generation-cancelled".into());
    agent_execution.owner_kind = Some("stage_execution".into());
    agent_execution.owner_id = Some(stage_execution_id.to_string());
    agent_executions::insert(&pool, &agent_execution)
        .await
        .expect("insert cancelled agent execution");

    let work_item_id = "p082-r17-cancelled-late-output-import";
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: work_item_id.into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_impl",
                "stage_execution_id": stage_execution_id.to_string(),
                "agent_id": "worker"
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_impl".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .expect("insert running late-output work item");

    let claim_key = ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: work_item_id.into(),
    };
    artifact_contracts::insert_source_generation_claim(
        &pool,
        ArtifactSourceGenerationClaim {
            key: claim_key.clone(),
            current_session_generation_id: Some("generation-cancelled".into()),
            claim_state: ArtifactSourceClaimState::Closed,
            superseding_work_item_id: Some("p082-r17-active-replacement".into()),
            superseded_by_agent_execution_id: Some(AgentExecutionId::new().to_string()),
            supersession_journal_id: Some("p082-r17-supersession".into()),
            superseded_at: Some(now),
            closed_at: Some(now),
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .expect("insert closed source claim");

    let active_artifact_id = ArtifactId::new();
    let active_generation_id = "p082-r17-active-generation";
    artifact_contracts::upsert_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: active_artifact_id,
            contract_id: "prepush_review_v1".into(),
            canonical_path: "prepush_review".into(),
            raw_path: "review/active-prepush.json".into(),
            raw_status: "PASS".into(),
            generation_id: active_generation_id.into(),
            source_agent_execution_id: None,
            source_stage_execution_id: Some(stage_execution_id.to_string()),
            source_session_generation_id: Some("generation-active".into()),
            source_work_item_id: Some("p082-r17-active-work".into()),
            supersedes_generation_id: None,
            output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .expect("insert active contract generation");
    let active_projection_before = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .expect("active projection before late output")
        .expect("active projection exists before late output");
    let active_run_state_contract_before = active_projection_before
        .run_state_json
        .pointer("/active_artifacts/prepush_review_v1")
        .cloned()
        .expect("run-state active contract before late output");
    let active_index_contract_before = active_projection_before
        .active_index_json
        .pointer("/contracts/prepush_review_v1")
        .cloned()
        .expect("active-index contract before late output");

    let declared = DeclaredOutput {
        output_name: "prepush_review".into(),
        target_path: output_path.to_string_lossy().into_owned(),
        schema: Some(OutputSchema {
            contract_id: "prepush_review_v1".into(),
            format: "json".into(),
            human_format: None,
            machine_format: Some("json".into()),
            validation_mode: Some("strict_structured".into()),
            normalized_artifact_name: None,
            raw_artifact_name: None,
            required_fields: vec!["status".into()],
        }),
        reuse_policy: None,
        companion_output_name: None,
        companion_path: None,
    };
    let captured = CapturedOutput {
        declared: declared.clone(),
        machine_bytes: Some(output_bytes),
        companion_bytes: None,
    };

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
    executor
        .p082_import_declared_contract_outputs_for_regression(
            &[declared],
            &[captured],
            &workspace_root.to_string_lossy(),
            run_id,
            "state_impl",
            "worker",
            "claude",
            None,
            stage_execution_id,
            agent_execution_id,
            work_item_id,
            &claim_key,
            Some("generation-cancelled"),
            AgentStatus::Cancelled,
            now,
        )
        .await
        .expect("import cancelled late output through executor path");

    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .expect("runtime facts query")
        .expect("runtime facts");
    assert_eq!(
        facts.output_settlement,
        AgentOutputSettlement::IgnoredLateOutputs,
        "P082-R17 must settle cancelled provider output as ignored late output"
    );
    assert_eq!(facts.ignored_late_output_count, 1);
    assert!(!facts.valid_required_outputs);

    let source_status: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id = ?1")
        .bind(work_item_id)
        .fetch_one(&pool)
        .await
        .expect("source work item status");
    assert_eq!(
        source_status, "failed",
        "P082-R17 source work item must be terminal after ignored late output settlement"
    );
    let session_status: String =
        sqlx::query_scalar("SELECT status FROM session_generations WHERE id = ?1")
            .bind("generation-cancelled")
            .fetch_one(&pool)
            .await
            .expect("R17 session generation status");
    assert_eq!(
        session_status, "closed",
        "P082-R17 must terminalize the cancelled source session generation"
    );
    let closed_event_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
           FROM session_events
           WHERE generation_id = ?1
             AND event_type = 'closed'
             AND json_extract(details_json, '$.agent_execution_id') = ?2"#,
    )
    .bind("generation-cancelled")
    .bind(agent_execution_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("R17 session event count");
    assert_eq!(
        closed_event_count, 1,
        "P082-R17 must record durable session_events evidence for cancelled provider output"
    );

    let active_after: Option<String> = sqlx::query_scalar(
        "SELECT generation_id FROM active_artifact_contracts WHERE run_id = ?1 AND contract_id = ?2",
    )
    .bind(run_id.to_string())
    .bind("prepush_review_v1")
    .fetch_optional(&pool)
    .await
    .expect("active contract query");
    assert_eq!(
        active_after.as_deref(),
        Some(active_generation_id),
        "P082-R17 late output must not replace active contract truth"
    );
    let active_projection_after = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .expect("active projection after late output")
        .expect("active projection exists after late output");
    assert_eq!(
        active_projection_after
            .run_state_json
            .pointer("/active_artifacts/prepush_review_v1"),
        Some(&active_run_state_contract_before),
        "P082-R17 late output must leave run-state active artifact projection unchanged"
    );
    assert_eq!(
        active_projection_after
            .active_index_json
            .pointer("/contracts/prepush_review_v1"),
        Some(&active_index_contract_before),
        "P082-R17 late output must leave active-index contract projection unchanged"
    );

    let ignored_generation: Option<(String, i64)> = sqlx::query_as(
        r#"SELECT output_settlement, source_generation_verified
           FROM artifact_contract_generations
           WHERE run_id = ?1
             AND contract_id = ?2
             AND source_agent_execution_id = ?3
           ORDER BY created_at DESC
           LIMIT 1"#,
    )
    .bind(run_id.to_string())
    .bind("prepush_review_v1")
    .bind(agent_execution_id.to_string())
    .fetch_optional(&pool)
    .await
    .expect("ignored generation query");
    assert!(
        ignored_generation
            .as_ref()
            .is_some_and(|(settlement, verified)| {
                settlement == "ignored_late_outputs" && *verified == 0
            }),
        "P082-R17 ignored late output must persist as an unverified ignored artifact generation"
    );

    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id)
        .await
        .expect("readbacks_for_run");
    let r17 = readbacks
        .iter()
        .find(|row| row.get("scenario_id").and_then(|value| value.as_str()) == Some("P082-R17"))
        .expect("P082-R17 readback");
    assert_eq!(
        r17.get("recovery_reason_code")
            .and_then(|value| value.as_str()),
        Some(domain::recovery_matrix::REASON_CANCELLED_PROVIDER_LATE_OUTPUT_IGNORED)
    );
    assert_eq!(
        r17.pointer("/recovery_late_output_settlement/active_projection_changed")
            .and_then(|value| value.as_bool()),
        Some(false),
        "P082-R17 readback must prove active projection was unchanged"
    );
    assert_eq!(
        r17.pointer("/recovery_late_output_settlement/cancelled_provider_session")
            .and_then(|value| value.as_bool()),
        Some(true),
        "P082-R17 readback must identify cancelled provider output"
    );
    assert_eq!(
        r17.pointer("/recovery_late_output_settlement/source_work_item_terminal_status")
            .and_then(|value| value.as_str()),
        Some("failed"),
        "P082-R17 readback must prove terminal source work item settlement"
    );

    assert!(
        retry_stage_execution_authorities::list_by_run(&pool, run_id)
            .await
            .expect("retry authorities")
            .is_empty(),
        "P082-R17 late-output quarantine must not create retry authority"
    );
    let side_effect_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM side_effects WHERE run_id = ?1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .expect("side effect count");
    assert_eq!(
        side_effect_count, 0,
        "P082-R17 late-output quarantine must not create side effects"
    );
}

#[tokio::test]
async fn p082_successful_import_then_complete_accepts_closed_claim_and_enqueues_advance() {
    assert_successful_import_respects_host_fence(false).await;
}

#[tokio::test]
async fn host_interruption_import_transaction_rejects_completed_result() {
    assert_successful_import_respects_host_fence(true).await;
}

async fn assert_successful_import_respects_host_fence(host_fenced: bool) {
    use acp::AcpRuntimeManager;
    use domain::agent::ArtifactSourceClaimState;
    use domain::artifact_contracts::{
        ArtifactSourceGenerationClaim, ArtifactSourceGenerationClaimKey,
    };
    use domain::mediation::OwnerKind;
    use engine::contracts::{CapturedOutput, DeclaredOutput};
    use engine::executor::BackgroundExecutor;
    use workflow::plan::OutputSchema;

    let pool = test_pool().await;
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace_root = temp.path().join("workspace");
    let artifact_root = temp.path().join("artifacts");
    std::fs::create_dir_all(&workspace_root).expect("workspace root");
    std::fs::create_dir_all(&artifact_root).expect("artifact root");
    let output_path = artifact_root
        .join("implementation")
        .join("self-assessment.json");
    std::fs::create_dir_all(output_path.parent().expect("output parent"))
        .expect("output parent dir");
    let output_bytes = br#"{"implementation_complete":true,"verification_green":true,"remaining_code_tasks":[],"handoff_tasks":[],"known_risks":[],"tests_run":["focused regression"],"docs_impacted":[]}"#.to_vec();
    std::fs::write(&output_path, &output_bytes).expect("write declared output");

    let now = Utc::now();
    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.to_string_lossy().into_owned();
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.expect("insert run");

    let stage_execution_id = StageExecutionId::new();
    let mut stage = make_stage(stage_execution_id, run_id, StageStatus::Running);
    stage.stage_id = "state_impl".into();
    stages::insert(&pool, &stage).await.expect("insert stage");

    let agent_execution_id = AgentExecutionId::new();
    let mut agent_execution = make_agent_execution(stage_execution_id, AgentStatus::Running);
    agent_execution.id = agent_execution_id;
    agent_execution.agent_id = "code_writer".into();
    agent_execution.provider = "codex".into();
    agent_executions::insert(&pool, &agent_execution)
        .await
        .expect("insert running agent execution");

    let work_item_id = "p082-successful-import-complete";
    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: work_item_id.into(),
            kind: db::work_item::WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "state_impl",
                "stage_execution_id": stage_execution_id.to_string(),
                "agent_id": "code_writer",
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string(),
                    "session_generation_id": "generation-success"
                }
            })
            .to_string(),
            status: db::work_item::WorkItemStatus::Running,
            run_id: Some(run_id),
            stage_id: Some("state_impl".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .expect("insert running invoke work item");

    let claim_key = ArtifactSourceGenerationClaimKey {
        run_id,
        owner_kind: OwnerKind::StageExecution,
        owner_id: stage_execution_id.to_string(),
        stage_execution_id: Some(stage_execution_id),
        agent_execution_id,
        source_work_item_id: work_item_id.into(),
    };
    artifact_contracts::insert_source_generation_claim(
        &pool,
        ArtifactSourceGenerationClaim {
            key: claim_key.clone(),
            current_session_generation_id: Some("generation-success".into()),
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
    .expect("insert active source claim");

    let declared = DeclaredOutput {
        output_name: "implementation_self_assessment".into(),
        target_path: output_path.to_string_lossy().into_owned(),
        schema: Some(OutputSchema {
            contract_id: "implementation_self_assessment_v2".into(),
            format: "json".into(),
            human_format: None,
            machine_format: Some("json".into()),
            validation_mode: Some("strict_structured".into()),
            normalized_artifact_name: None,
            raw_artifact_name: None,
            required_fields: vec![
                "implementation_complete".into(),
                "verification_green".into(),
                "remaining_code_tasks".into(),
                "handoff_tasks".into(),
                "known_risks".into(),
                "tests_run".into(),
                "docs_impacted".into(),
            ],
        }),
        reuse_policy: None,
        companion_output_name: None,
        companion_path: None,
    };
    let captured = CapturedOutput {
        declared: declared.clone(),
        machine_bytes: Some(output_bytes),
        companion_bytes: None,
    };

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
    if host_fenced {
        scheduler::insert_host_interruption_epoch(
            &pool,
            &scheduler::HostInterruptionEpoch {
                id: "import-fence".into(),
                kind: "system_sleep".into(),
                started_at: now,
                ended_at: Some(now),
                monotonic_gap_ms: None,
                wall_clock_gap_ms: None,
                details_json: None,
                created_at: now,
            },
        )
        .await
        .unwrap();
        scheduler::insert_host_interruption_affected_execution(
            &pool,
            &scheduler::HostInterruptionAffectedExecution {
                epoch_id: "import-fence".into(),
                agent_execution_id: agent_execution_id.to_string(),
                run_id: Some(run_id.to_string()),
                stage_execution_id: stage_execution_id.to_string(),
                provider_family: Some("codex".into()),
                action: "requeue".into(),
                previous_status: "running".into(),
                settlement_status: "cleanup_pending".into(),
                cleanup_status: "pending".into(),
                quota_budget_effect: "not_consumed".into(),
                retry_enqueued_at: None,
                created_at: now,
            },
        )
        .await
        .unwrap();
    }
    let imported = executor
        .p082_import_declared_contract_outputs_for_regression(
            &[declared],
            &[captured],
            &workspace_root.to_string_lossy(),
            run_id,
            "state_impl",
            "code_writer",
            "codex",
            None,
            stage_execution_id,
            agent_execution_id,
            work_item_id,
            &claim_key,
            Some("generation-success"),
            AgentStatus::Completed,
            now,
        )
        .await;
    if host_fenced {
        assert!(
            imported.is_err(),
            "the import transaction must reject a host-fenced result"
        );
        assert_eq!(
            artifact_contracts::load_source_generation_claim(&pool, &claim_key)
                .await
                .unwrap()
                .unwrap()
                .claim_state,
            ArtifactSourceClaimState::Active
        );
        assert_eq!(
            agent_executions::find_by_id(&pool, agent_execution_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            AgentStatus::Running
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM artifact_contract_generations WHERE run_id = ?1"
            )
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM artifacts WHERE run_id = ?1")
                .bind(run_id.to_string())
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert!(
            agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            work_items::list_by_run(&pool, run_id).await.unwrap().len(),
            1
        );
        return;
    }
    imported.expect("import successful declared output through executor path");
    assert_eq!(
        agent_executions::find_by_id(&pool, agent_execution_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        AgentStatus::Completed,
        "accepted output and terminal execution must commit together before host can claim it"
    );

    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_execution_id)
        .await
        .expect("runtime facts query")
        .expect("runtime facts");
    assert_eq!(
        facts.output_settlement,
        AgentOutputSettlement::ValidOutputsFromCompletedExecution
    );
    assert!(facts.valid_required_outputs);
    let claim = artifact_contracts::load_source_generation_claim(&pool, &claim_key)
        .await
        .expect("load source claim")
        .expect("source claim");
    assert_eq!(claim.claim_state, ArtifactSourceClaimState::Closed);

    let later_host =
        engine::host_interruption::HostInterruptionService::new(pool.clone(), work_queue.clone())
            .record_and_requeue(engine::host_interruption::HostInterruptionEvent {
                kind: engine::host_interruption::HostInterruptionKind::SystemSleep,
                started_at: now,
                ended_at: Some(Utc::now()),
                monotonic_gap_ms: None,
                wall_clock_gap_ms: None,
                details_json: None,
            })
            .await
            .unwrap();
    assert_eq!(
        later_host.affected_executions, 0,
        "committed import wins before host capture"
    );

    work_queue
        .complete(work_item_id)
        .await
        .expect("closed same-owner source claim with valid runtime facts completes");

    let item = work_items::find_by_id(&pool, work_item_id)
        .await
        .expect("work item query")
        .expect("work item");
    assert_eq!(item.status, db::work_item::WorkItemStatus::Completed);
    let agent_status: String =
        sqlx::query_scalar("SELECT status FROM agent_executions WHERE id = ?1")
            .bind(agent_execution_id.to_string())
            .fetch_one(&pool)
            .await
            .expect("agent status");
    assert_eq!(agent_status, AgentStatus::Completed.to_string());
    let advance = work_items::find_by_id(&pool, &format!("advance-after-invoke:{work_item_id}"))
        .await
        .expect("post-invoke advance query")
        .expect("post-invoke AdvanceRun");
    assert_eq!(advance.kind, db::work_item::WorkItemKind::AdvanceRun);
    assert_eq!(advance.status, db::work_item::WorkItemStatus::Pending);
}

#[tokio::test]
async fn p082_release_side_effect_retry_block_metric_uses_durable_status_label() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
    let run_id = RunId::new();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .expect("insert run");
    let stage_id = StageExecutionId::new();
    stages::insert(&pool, &make_stage(stage_id, run_id, StageStatus::Running))
        .await
        .expect("insert stage");

    let mut effect = make_p091_side_effect(run_id, stage_id);
    effect.status = SideEffectStatus::Prepared;
    effect.created_at = now;
    effect.updated_at = now;
    side_effects::insert(&pool, &effect)
        .await
        .expect("insert unresolved side effect");

    let before = db::metrics::get_counter_with_label(
        "p082_release_side_effect_retry_block_total",
        "prepared:release_retry",
    );
    let result =
        engine::side_effects::run_unresolved_effects_preflight(&pool, &run_id, "release_retry")
            .await;
    assert!(
        result.is_err(),
        "unresolved side effect must block release retry"
    );
    let after = db::metrics::get_counter_with_label(
        "p082_release_side_effect_retry_block_total",
        "prepared:release_retry",
    );
    assert_eq!(
        after,
        before + 1,
        "P082 metric label must use durable side_effects.status, not reconciliation reason"
    );
    assert_eq!(
        db::metrics::get_counter_with_label(
            "p082_release_side_effect_retry_block_total",
            "unresolved_prepared:release_retry",
        ),
        0,
        "P082 metric must not use ReconciliationBlockReason labels"
    );
}

#[tokio::test]
async fn p082_retry_agent_execution_side_effect_rejection_increments_mutation_rejected_metric() {
    let pool = test_pool().await;
    let now = Utc::now();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id))
        .await
        .expect("insert idea");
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
    agent_executions::insert(&pool, &execution)
        .await
        .expect("insert failed agent execution");

    work_items::enqueue(
        &pool,
        &db::work_item::WorkItem {
            id: format!("source-invoke-{agent_execution_id}"),
            kind: WorkItemKind::InvokeAgent,
            payload_json: serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "release",
                "stage_execution_id": stage_id.to_string(),
                "agent_id": "release_agent",
                "prompt": "retry source",
                "p058_claimed": {
                    "agent_execution_id": agent_execution_id.to_string()
                }
            })
            .to_string(),
            status: WorkItemStatus::Completed,
            run_id: Some(run_id),
            stage_id: Some("release".into()),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .expect("insert completed source InvokeAgent work item");

    let mut effect = make_p091_side_effect(run_id, stage_id);
    effect.agent_execution_id = Some(agent_execution_id);
    effect.status = SideEffectStatus::Prepared;
    side_effects::insert(&pool, &effect)
        .await
        .expect("insert unresolved side effect");

    let label = format!(
        "{}:RetryAgentExecution",
        recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION
    );
    let before =
        db::metrics::get_counter_with_label("p082_recovery_mutation_rejected_total", &label);
    let handler = make_command_handler(pool.clone());
    let result = handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "release".into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(agent_execution_id),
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
        "RetryAgentExecution must fail closed while unresolved side effects exist"
    );
    let after =
        db::metrics::get_counter_with_label("p082_recovery_mutation_rejected_total", &label);
    assert_eq!(
        after,
        before + 1,
        "P082: RetryAgentExecution side-effect rejection must emit mutation rejected metric"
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
    .expect("RetryAgentExecution side-effect rejection must leave a command journal row");
    assert_eq!(
        row.get::<String, _>("result_status"),
        "failed",
        "P082: RetryAgentExecution side-effect rejection must fail the command journal row"
    );
    let payload_json: String = row.get("payload_json");
    assert!(
        !payload_json.contains("p082_recovery_matrix_readback"),
        "P082 readback must not mutate command_journal.payload_json"
    );
    let journal_error: String = row.get("error");
    let envelope = recovery_matrix::parse_command_journal_error_envelope(&journal_error)
        .expect("RetryAgentExecution side-effect rejection must store a valid P082 envelope");
    let readback = &envelope["p082_recovery_matrix_readback"];
    assert_eq!(readback["scenario_id"], serde_json::json!("P082-R07"));
    assert_eq!(
        readback["recovery_reason_code"],
        serde_json::json!(recovery_matrix::REASON_REQUIRES_EFFECT_RECONCILIATION)
    );
    assert!(
        !readback["recovery_side_effect_blocking_status"].is_null(),
        "P082-R07 side-effect rejection must expose operator-safe blocking status"
    );

    let stage_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM stage_executions WHERE run_id = ?1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stage_count, 1,
        "RetryAgentExecution side-effect rejection must not clone the stage"
    );
    let work_items = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        work_items.len(),
        1,
        "RetryAgentExecution side-effect rejection must not enqueue follow-up work"
    );
    assert!(
        work_items
            .iter()
            .all(|item| !item.id.starts_with("p058-targeted-retry:")),
        "RetryAgentExecution side-effect rejection must not enqueue targeted retry work"
    );
}
