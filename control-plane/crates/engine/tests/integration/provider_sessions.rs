#[tokio::test]
async fn mcp_resolution_persistence_tests() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("mcp-config.yaml");
    std::fs::write(
        &registry_path,
        r#"
mcp:
  xcode:
    type: xcode_broker
"#,
    )
    .unwrap();
    let _env_guard = CODEX_CONFIG_ENV_LOCK.lock().await;
    let previous_registry = std::env::var("CHAINWORKS_CODEX_CONFIG_PATH").ok();
    std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", &registry_path);
    let xcode_resolution =
        engine::mcp::resolve_mcp_servers(&["xcode".to_string()], Some("xcode_profile"), "auggie");
    assert!(
        xcode_resolution.payloads.iter().any(|payload| matches!(
            payload.transport,
            acp::ResolvedMcpServerTransport::XcodeBrokerIntent { .. }
        )),
        "fixture registry should resolve xcode to a broker intent"
    );

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = tmp.path().join("artifacts").to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "mcp_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
        Arc::new(AcpRuntimeManager::new()),
        events,
    );
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("mcp_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "mcp_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "mcp-agent",
                "provider": "claude",
                "session_reuse_scope": serde_json::Value::Null,
                "backend_profile_id": "codex_with_missing_mcp",
                "requested_mcp_server_ids": ["missing-extension"]
            }),
        )
        .await
        .unwrap();

    let processed = executor.process_next_item().await.unwrap();
    if let Some(previous_registry) = previous_registry {
        std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", previous_registry);
    } else {
        std::env::remove_var("CHAINWORKS_CODEX_CONFIG_PATH");
    }

    assert!(
        processed,
        "expected queued InvokeAgent work item to process"
    );
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions.first().expect("agent execution should persist");
    assert_eq!(execution.status, AgentStatus::Failed);
    assert_eq!(
        execution.requested_mcp_extensions_json.as_deref(),
        Some(r#"["missing-extension"]"#)
    );
    assert_eq!(
        execution.denied_mcp_extensions_json.as_deref(),
        Some(r#"["missing-extension"]"#)
    );
    assert!(execution
        .mcp_blocking_issues_json
        .as_deref()
        .unwrap()
        .contains("missing-extension"));
    assert_eq!(execution.actual_mcp_extensions_json.as_deref(), Some("[]"));
    assert_eq!(execution.actual_mcp_runtime_ids_json.as_deref(), Some("[]"));
    let observation: serde_json::Value =
        serde_json::from_str(execution.actual_mcp_observation_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        observation["source"],
        serde_json::json!("mcp_resolution_blocked_before_session_new")
    );
    assert_eq!(
        observation["trust_level"],
        serde_json::json!("authoritative_no_session")
    );
    assert_eq!(
        observation["actual_equals_predicted"],
        serde_json::json!(false)
    );

    let settled = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settled.status, StageStatus::Failed);
    assert!(
        settled.evidence_packet_json.is_some(),
        "MCP blocked stage should get failed-stage evidence"
    );
}

#[tokio::test]
async fn xcode_broker_fail_closed_observation_is_persisted_from_acp_sink() {
    use acp::AcpRuntimeManager;
    use domain::events::DomainEvent;
    use domain::xcode_runtime::{XcodeRuntimeFailureClass, XcodeRuntimeObservation};
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let registry_path = tmp.path().join("mcp-config.yaml");
    std::fs::write(
        &registry_path,
        r#"
mcp:
  xcode:
    type: xcode_broker
"#,
    )
    .unwrap();
    let _env_guard = CODEX_CONFIG_ENV_LOCK.lock().await;
    let previous_registry = std::env::var("CHAINWORKS_CODEX_CONFIG_PATH").ok();
    std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", &registry_path);

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = tmp.path().join("artifacts").to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "xcode_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let mut event_rx = events.subscribe();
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
        Arc::new(AcpRuntimeManager::new()),
        events.clone(),
    );
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("xcode_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "xcode_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "xcode-agent",
                "provider": "auggie",
                "backend_profile_id": "xcode_profile",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "xcode_profile",
                "requested_mcp_server_ids": ["xcode"]
            }),
        )
        .await
        .unwrap();

    let result = executor.process_next_item().await;
    if let Some(previous_registry) = previous_registry {
        std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", previous_registry);
    } else {
        std::env::remove_var("CHAINWORKS_CODEX_CONFIG_PATH");
    }

    let error = result.expect_err("unsupported provider should fail closed");
    assert!(
        error.to_string().contains("provider_http_mcp_unsupported"),
        "unexpected error: {error:#}"
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match event_rx.recv().await.unwrap() {
                DomainEvent::StageStatusChanged {
                    run_id: observed_run_id,
                    stage_execution_id: observed_stage_execution_id,
                    status,
                } if observed_run_id == run_id && observed_stage_execution_id == stage_exec_id => {
                    assert_eq!(status, StageStatus::Running);
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("late Xcode observation append should notify stage subscribers");

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions.first().expect("agent execution should persist");
    let observation_json = execution
        .actual_xcode_runtime_observation_json
        .as_deref()
        .expect("ACP Xcode sink should persist an observation");
    let observation: XcodeRuntimeObservation = serde_json::from_str(observation_json).unwrap();
    assert_eq!(observation.mcp_broker_observations.len(), 1);
    let broker_observation = &observation.mcp_broker_observations[0];
    assert_eq!(
        broker_observation.backend_start_disposition,
        "failed_closed_before_session_new"
    );
    assert_eq!(
        broker_observation.backend_failure_class,
        Some(XcodeRuntimeFailureClass::ProviderHttpMcpUnsupported)
    );
    assert_eq!(
        broker_observation.originating_execution_id.as_deref(),
        Some(execution.id.to_string().as_str())
    );
}

#[tokio::test]
async fn test_reset_session_marks_generation_reset_and_next_policy_is_fresh_after_reset() {
    use db::repos::sessions;
    use domain::commands::ResetSessionCmd;
    use domain::session::{
        SessionGeneration, SessionGenerationStatus, SessionLineage, SessionReuseDisposition,
    };
    use engine::session::policy::{ensure_policy, SessionPolicyInput};

    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "reset_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let lineage = SessionLineage {
        id: "lineage-reset".into(),
        run_id: run_id.to_string(),
        agent_id: "worker".into(),
        lineage_id: "worker".into(),
        session_reuse_scope: "same_invocation_owner".into(),
        session_family_id: None,
        active_generation_id: Some("generation-reset".into()),
        created_at: now,
        closed_at: None,
    };
    sessions::insert_lineage(&pool, &lineage).await.unwrap();
    sessions::insert_generation(
        &pool,
        &SessionGeneration {
            id: "generation-reset".into(),
            lineage_id: lineage.id.clone(),
            generation: 1,
            invocation_owner_key: "owner".into(),
            provider_session_id: Some("provider-session".into()),
            binding_fingerprint: "fingerprint".into(),
            rehydrated_from_checkpoint_artifact_id: None,
            working_directory: "/tmp/ws".into(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "sonnet".into(),
            status: SessionGenerationStatus::Active,
            turn_count: 1,
            estimated_input_tokens: 0,
            latest_cached_input_tokens: None,
            latest_output_tokens: None,
            latest_model_context_window: None,
            cumulative_prompt_tokens: 0,
            cumulative_cost_cents: 0,
            created_at: now,
            last_activity_at: None,
            ended_at: None,
            end_reason: None,
        },
    )
    .await
    .unwrap();

    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Running);
    execution.session_lineage_id = Some(lineage.id.clone());
    execution.session_generation_id = Some("generation-reset".into());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::ResetSession(ResetSessionCmd {
                run_id,
                stage_id: "reset_stage".into(),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let stage = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stage.status, StageStatus::Pending);

    let lineage_after = sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "worker")
        .await
        .unwrap()
        .unwrap();
    assert!(lineage_after.active_generation_id.is_none());

    let generations = sessions::list_generations_for_lineage(&pool, &lineage.id)
        .await
        .unwrap();
    assert_eq!(generations[0].status, SessionGenerationStatus::Reset);
    assert_eq!(generations[0].end_reason.as_deref(), Some("operator_reset"));

    let decision = ensure_policy(
        &pool,
        SessionPolicyInput {
            run_id: run_id.to_string(),
            agent_id: "worker".into(),
            provider: "claude".into(),
            model: "sonnet".into(),
            working_directory: "/tmp/ws".into(),
            workspace_mode: "read_only".into(),
            session_reuse_scope: Some("same_invocation_owner".into()),
            session_family_id: None,
            invocation_owner_key: "new-owner".into(),
            binding_fingerprint: "fingerprint".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        decision.disposition,
        SessionReuseDisposition::FreshAfterReset
    );
}

// ---------------------------------------------------------------------------
// InvokeAgent end-to-end parity harness (P027 / ARCH-001 / REQ-009)
//
// Proves the full daemon path:
//   BackgroundExecutor → AcpRuntimeManager → fixture ACP binary
//   → artifact persistence → projection rebuild → stage settlement
//
// This is the "bounded real runtime-backed daemon slice" required by R4.
// ---------------------------------------------------------------------------

/// BackgroundExecutor.process_next_item() drives a real ACP subprocess that
/// speaks the JSON-RPC 2.0 ACP protocol, persists the artifact it creates,
/// settles the stage, and rebuilds projections — all through the same code
/// path that runs in production.
///
/// The fixture is a Python script that completes the full ACP handshake
/// (initialize → session/new → session/prompt) and creates `report.json`
/// inside the workspace_root it receives via `session/new.params.cwd`.
/// The transport discovers the new file via workspace diff and returns it
/// as an artifact path.
#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_end_to_end_with_fixture_binary() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use db::repos::projections;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    // Write a Python ACP fixture script.  It speaks the full JSON-RPC 2.0 ACP
    // protocol: initialize → session/new → session/prompt → (optional) session/close.
    // During session/prompt it creates report.json in the cwd it received.
    let script = tmp.path().join("acp_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
import sys, json, os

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
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
if msg is None: sys.exit(1)
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "e2e-fixture-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
if msg is None: sys.exit(1)
artifact = os.path.join(cwd, "report.json")
with open(artifact, "w") as f:
    f.write('{"summary":"ok"}\n')
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":"Done."}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

try:
    recv()   # session/close — best-effort
except Exception:
    pass

sys.exit(0)
"#).unwrap();
    {
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
    }

    // Build an AcpRuntimeManager wired to the fixture adapter.
    let fixture_adapter = Arc::new(ClaudeAgentAdapter::new_with_binary(
        script.to_str().unwrap(),
    )) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    // Insert canonical domain entities.
    // workspace_root points at the tempdir so the executor sends it to the
    // fixture via session/new.params.cwd, and the transport scans it for artifacts.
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
            workflow_id: "wf-e2e".into(),
            workflow_title: "E2E Test Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "build_stage".into();
    stage.label = "Build Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    // Wire up BackgroundExecutor.
    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        work_queue.clone(),
    ));
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    // Enqueue a fully-populated InvokeAgent work item.
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("build_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "build_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "claude",
                "session_reuse_scope": serde_json::Value::Null,
                "legacy_broad_discovery_policy": "workflow_opt_in",
            }),
        )
        .await
        .unwrap();

    // Process the work item through the real executor path.
    let processed = executor.process_next_item().await.unwrap();
    assert!(
        processed,
        "process_next_item must return true when a work item is available"
    );

    // Stage must be settled as Completed.
    let settled = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        settled.status,
        StageStatus::Completed,
        "stage must be Completed after successful ACP session"
    );

    // Artifact must be persisted in the canonical artifacts table.
    let persisted_artifacts = db::repos::artifacts::list_by_run(&pool, run_id)
        .await
        .unwrap();
    assert_eq!(
        persisted_artifacts.len(),
        1,
        "exactly one artifact must be persisted (report.json created by the fixture)"
    );
    let art = &persisted_artifacts[0];
    assert!(
        art.file_path.ends_with("report.json"),
        "artifact file_path must point to report.json, got: {}",
        art.file_path
    );
    assert_eq!(
        art.format.to_string(),
        "json",
        "artifact format must be derived from the .json extension"
    );
    assert_eq!(
        art.contract_id, "claude.output",
        "contract_id must be provider-scoped, not a stub"
    );

    // Projections must reflect the settled stage and its artifact.
    let stage_rows = projections::list_stages_projection(&pool, &run_id.to_string())
        .await
        .unwrap();
    let stage_proj = stage_rows
        .iter()
        .find(|s| s.stage_id == "build_stage")
        .expect("build_stage must appear in stage projection after rebuild");
    assert_eq!(
        stage_proj.status,
        StageStatus::Completed.to_string(),
        "stage projection status must match settled status"
    );
    assert!(
        stage_proj.has_artifacts,
        "stage projection must reflect that an artifact was created"
    );
}

#[tokio::test]
async fn test_invoke_agent_startup_error_marks_agent_execution_failed() {
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "startup_stage".into();
    stage.label = "Startup Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("startup_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "startup_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "startup-agent",
                "provider": "missing-provider",
                "session_reuse_scope": serde_json::Value::Null,
            }),
        )
        .await
        .unwrap();

    let err = executor
        .process_next_item()
        .await
        .expect_err("missing provider should fail ACP startup");
    assert!(
        err.to_string()
            .contains("No adapter registered for provider 'missing-provider'"),
        "unexpected error: {err}"
    );

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions
        .first()
        .expect("agent execution should be inserted before ACP startup");
    assert_eq!(execution.status, AgentStatus::Failed);
    assert!(
        execution.completed_at.is_some(),
        "failed startup execution must be terminal"
    );

    let queued = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        queued.iter().any(|item| {
            item.kind == db::work_item::WorkItemKind::AdvanceRun
                && item.status == db::work_item::WorkItemStatus::Pending
        }),
        "failed invoke_agent must enqueue AdvanceRun so fan-in can settle the stage"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_reuses_live_session_generation_end_to_end() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("reuse.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_reuse_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, os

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
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "reuse-engine-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
with open(os.path.join(cwd, "first.json"), "w") as f:
    f.write('{"turn": 1}\n')
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
with open(os.path.join(cwd, "second.json"), "w") as f:
    f.write('{"turn": 2}\n')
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
    let stage_one_id = StageExecutionId::new();
    let stage_two_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-reuse".into(),
            workflow_title: "Reuse Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage_one = make_stage(stage_one_id, run_id, StageStatus::Running);
    stage_one.stage_id = "reuse_stage_1".into();
    stages::insert(&pool, &stage_one).await.unwrap();

    let mut stage_two = make_stage(stage_two_id, run_id, StageStatus::Running);
    stage_two.stage_id = "reuse_stage_2".into();
    stages::insert(&pool, &stage_two).await.unwrap();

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
        events,
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("reuse_stage_1".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "reuse_stage_1",
                "stage_execution_id": stage_one_id.to_string(),
                "agent_id": "reuse-agent",
                "provider": "claude",
                "prompt": "reuse turn",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    assert!(executor.process_next_item().await.unwrap());

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should exist after first turn");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist after first turn");
    assert_eq!(generation.turn_count, 1);
    assert_eq!(
        generation.provider_session_id.as_deref(),
        Some("reuse-engine-session")
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("reuse_stage_2".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "reuse_stage_2",
                "stage_execution_id": stage_two_id.to_string(),
                "agent_id": "reuse-agent",
                "provider": "claude",
                "prompt": "reuse turn",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    for _ in 0..8 {
        let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
        if daemon_artifacts
            .iter()
            .any(|artifact| artifact.file_path.ends_with("second.json"))
        {
            break;
        }
        assert!(
            executor.process_next_item().await.unwrap(),
            "executor should process queued coordination or invoke work before second turn artifact appears"
        );
    }

    let generation_after = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should still exist after second turn");
    assert_eq!(generation_after.id, generation.id);

    let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        daemon_artifacts
            .iter()
            .any(|artifact| artifact.file_path.ends_with("first.json")),
        "first turn artifact missing: {:?}",
        daemon_artifacts
            .iter()
            .map(|artifact| artifact.file_path.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        daemon_artifacts
            .iter()
            .any(|artifact| artifact.file_path.ends_with("second.json")),
        "second turn artifact missing: {:?}",
        daemon_artifacts
            .iter()
            .map(|artifact| artifact.file_path.clone())
            .collect::<Vec<_>>()
    );

    acp.close_session(&generation.id).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn invoke_agent_repairs_missing_required_output_in_same_live_session() {
    use acp::adapters::{
        claude::ClaudeAgentAdapter, AcpAdapter, AcpLaunchSpec, AcpSessionNewSpec,
        LaunchResourceGuard,
    };
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("contract-repair.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let output_path = tmp
        .path()
        .join(".chainworks/review/implementation-summary.json");
    std::fs::create_dir_all(output_path.parent().unwrap()).unwrap();

    let script = tmp.path().join("acp_contract_repair_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json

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
    return json.loads(stripped)

msg = recv()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})
msg = recv()
session_id = "contract-repair-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"I forgot the required output."}]}}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
prompt_text = msg.get("params",{}).get("prompt",[{}])[0].get("text","")
if "Output Contract Repair" not in prompt_text:
    sys.exit(2)
payload = {"status":"code_complete","open_blockers":0,"must_fix":[],"recommended_next_step":"continue"}
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"<<<CHAINWORKS_OUTPUT:implementation_review_summary>>>" + json.dumps(payload) + "<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    struct FixtureNamedClaudeAdapter {
        inner: ClaudeAgentAdapter,
    }

    #[async_trait::async_trait]
    impl AcpAdapter for FixtureNamedClaudeAdapter {
        fn provider_name(&self) -> &str {
            "fixture"
        }

        fn prepare_launch_spec(
            &self,
            req: &acp::ExecutionRequest,
            resources: &mut LaunchResourceGuard,
        ) -> anyhow::Result<AcpLaunchSpec> {
            self.inner.prepare_launch_spec(req, resources)
        }

        fn prepare_session_new_spec(
            &self,
            req: &acp::ExecutionRequest,
        ) -> anyhow::Result<AcpSessionNewSpec> {
            self.inner.prepare_session_new_spec(req)
        }
    }

    let fixture_adapter = Arc::new(FixtureNamedClaudeAdapter {
        inner: ClaudeAgentAdapter::new_with_binary(script.to_str().unwrap()),
    }) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_exec_id = StageExecutionId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "contract_repair_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
        events,
    );

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("contract_repair_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "contract_repair_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "lead_orchestrator",
                "provider": "fixture",
                "prompt": "aggregate implementation reviews",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "contract-repair",
                "caller_principal_id": "test_operator",
                "declared_outputs": [{
                    "output_name": "implementation_review_summary",
                    "target_path": output_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "implementation_review_summary_v1",
                        "format": "json",
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "required_fields": ["status", "open_blockers", "must_fix", "recommended_next_step"]
                    }
                }]
            }),
        )
        .await
        .unwrap();

    assert!(process_due_item(&executor).await.unwrap());

    let settled = stages::find_by_id(&pool, stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settled.status, StageStatus::Completed);
    let output_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
    assert_eq!(output_json["status"], "code_complete");

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].status, AgentStatus::Completed);
    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, executions[0].id)
        .await
        .unwrap()
        .expect("runtime facts should be persisted");
    assert!(facts.valid_required_outputs);
    // P079: repair-sourced settlement must be ValidOutputsFromRepair, not
    // ValidOutputsFromCompletedExecution — the typed distinction is required by the
    // proposal acceptance criteria and the output_contract_repair evidence schema.
    assert_eq!(
        facts.output_settlement,
        domain::agent::AgentOutputSettlement::ValidOutputsFromRepair
    );

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "contract-repair")
            .await
            .unwrap()
            .expect("lineage should exist");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist");
    assert_eq!(generation.turn_count, 2);
    let repair_started_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_events WHERE generation_id = ?1 AND event_type = 'output_contract_repair_started'",
    )
    .bind(&generation.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(repair_started_count, 1);
    let repair_succeeded_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_events WHERE generation_id = ?1 AND event_type = 'output_contract_repair_succeeded'",
    )
    .bind(&generation.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(repair_succeeded_count, 1);
    acp.close_session(&generation.id).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_budget_snapshot_and_next_policy_uses_it() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use engine::session::fingerprint::{
        binding_fingerprint, invocation_owner_key, BindingFingerprintInput, InvocationOwnerKeyInput,
    };
    use engine::session::policy::{ensure_policy, SessionPolicyInput};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("budget.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_budget_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, os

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
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "budget-engine-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
with open(os.path.join(cwd, "budget.json"), "w") as f:
    f.write('{"turn": 1}\n')
send({
    "jsonrpc":"2.0",
    "method":"session/update",
    "params":{
        "update":{
            "kind":"usage",
            "usage":{
                "input_tokens": 60000,
                "cached_input_tokens": 6000,
                "output_tokens": 1200,
                "model_context_window": 200000
            }
        }
    }
})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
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
            workflow_id: "wf-budget".into(),
            workflow_title: "Budget Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "budget_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
        events,
    );

    let prompt = "budget turn from runtime telemetry";
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("budget_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "budget_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "budget-agent",
                "provider": "claude",
                "prompt": prompt,
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    let _ = executor.process_next_item().await;

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should exist after first turn");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist after first turn");
    assert_eq!(generation.turn_count, 1);
    assert_eq!(generation.estimated_input_tokens, 60_000);
    assert_eq!(generation.latest_cached_input_tokens, Some(6_000));
    assert_eq!(generation.latest_output_tokens, Some(1_200));
    assert_eq!(generation.latest_model_context_window, Some(200_000));
    assert_eq!(generation.cumulative_prompt_tokens, 60_000);
    assert!(generation.last_activity_at.is_some());
    assert_eq!(
        generation.provider_session_id.as_deref(),
        Some("budget-engine-session")
    );

    let run_id_str = run_id.to_string();
    let owner_key = invocation_owner_key(&InvocationOwnerKeyInput {
        run_id: &run_id_str,
        agent_id: "budget-agent",
        stage_lineage_id: "budget_stage",
        task_name: "budget_stage",
        owner_execution_lineage_id: "follow-up-owner",
    });
    let fingerprint = binding_fingerprint(&BindingFingerprintInput {
        agent_id: "budget-agent",
        provider: "claude",
        model: None,
        effort: None,
        prompt,
        working_directory: &workspace_root,
        workspace_mode: "read_only",
        worktree_write_enabled: false,
        worktree_strategy: None,
        inputs: &Vec::new(),
        outputs: &Vec::new(),
        backend_profile: None,
        permission_profile: None,
        mcp_servers: &Vec::new(),
        xcode_broker_contract_hash: None,
        xcode_broker_required: false,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        skill_snapshot_hash: None,
        skill_ref: None,
        skill_role: None,
        output_contract: None,
        max_turns: None,
        temperature: None,
    });
    let decision = ensure_policy(
        &pool,
        SessionPolicyInput {
            run_id: run_id.to_string(),
            agent_id: "budget-agent".into(),
            provider: "claude".into(),
            model: "default".into(),
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            session_reuse_scope: Some("same_agent_family_within_run".into()),
            session_family_id: Some("proposal-loop".into()),
            invocation_owner_key: owner_key,
            binding_fingerprint: fingerprint,
        },
    )
    .await
    .unwrap();

    assert_eq!(
        decision.disposition,
        domain::session::SessionReuseDisposition::ReusedAfterResume
    );
    assert!(!decision.should_reuse_live_session);
    assert!(decision
        .generation
        .rehydrated_from_checkpoint_artifact_id
        .is_some());

    acp.close_session(&generation.id).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_runtime_cost_and_next_policy_invalidates_on_cost_budget() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use engine::session::fingerprint::{
        binding_fingerprint, invocation_owner_key, BindingFingerprintInput, InvocationOwnerKeyInput,
    };
    use engine::session::policy::{ensure_policy, SessionPolicyInput};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("budget-cost.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_budget_cost_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, os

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
session_id = "budget-cost-session"
cwd = msg.get("params",{}).get("cwd","/tmp")
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
with open(os.path.join(cwd, "budget-cost.json"), "w") as f:
    f.write('{"turn": 1}\n')
send({
    "jsonrpc":"2.0",
    "method":"session/update",
    "params":{
        "update":{
            "kind":"usage",
            "usage":{
                "cost_cents": 600,
                "input_tokens": 2000,
                "cached_input_tokens": 1000,
                "output_tokens": 200,
                "model_context_window": 200000
            }
        }
    }
})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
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
            workflow_id: "wf-budget-cost".into(),
            workflow_title: "Budget Cost Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "budget_cost_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
        events,
    );

    let prompt = "budget cost turn from runtime telemetry";
    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("budget_cost_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "budget_cost_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "budget-agent",
                "provider": "claude",
                "prompt": prompt,
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();
    assert!(executor.process_next_item().await.unwrap());

    let lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should exist after first turn");
    let generation = sessions::find_active_generation(&pool, &lineage.id)
        .await
        .unwrap()
        .expect("active generation should exist after first turn");
    assert_eq!(generation.cumulative_cost_cents, 600);
    assert_eq!(generation.estimated_input_tokens, 2_000);

    let run_id_str = run_id.to_string();
    let owner_key = invocation_owner_key(&InvocationOwnerKeyInput {
        run_id: &run_id_str,
        agent_id: "budget-agent",
        stage_lineage_id: "budget_cost_stage",
        task_name: "budget_cost_stage",
        owner_execution_lineage_id: &stage_exec_id.to_string(),
    });
    let fingerprint = binding_fingerprint(&BindingFingerprintInput {
        agent_id: "budget-agent",
        provider: "claude",
        model: None,
        effort: None,
        prompt,
        working_directory: &workspace_root,
        workspace_mode: "read_only",
        worktree_write_enabled: false,
        worktree_strategy: None,
        inputs: &Vec::new(),
        outputs: &Vec::new(),
        backend_profile: None,
        permission_profile: None,
        mcp_servers: &Vec::new(),
        xcode_broker_contract_hash: None,
        xcode_broker_required: false,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        skill_snapshot_hash: None,
        skill_ref: None,
        skill_role: None,
        output_contract: None,
        max_turns: None,
        temperature: None,
    });
    let decision = ensure_policy(
        &pool,
        SessionPolicyInput {
            run_id: run_id.to_string(),
            agent_id: "budget-agent".into(),
            provider: "claude".into(),
            model: "default".into(),
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            session_reuse_scope: Some("same_agent_family_within_run".into()),
            session_family_id: Some("proposal-loop".into()),
            invocation_owner_key: owner_key,
            binding_fingerprint: fingerprint,
        },
    )
    .await
    .unwrap();

    assert_eq!(
        decision.disposition,
        domain::session::SessionReuseDisposition::FreshAfterBudget
    );
    assert!(!decision.should_reuse_live_session);

    acp.close_session(&generation.id).await.unwrap();
}

#[tokio::test]
async fn p082_r04_startup_repair_invalidates_duplicate_active_session_owner() {
    let pool = test_pool().await;
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let now = Utc::now();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    for index in 1..=2 {
        let lineage_id = format!("p082-r04-engine-lineage-{index}");
        let generation_id = format!("p082-r04-engine-generation-{index}");
        sqlx::query(
            r#"INSERT INTO session_lineages
               (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
                active_generation_id, created_at, closed_at)
               VALUES (?1, ?2, 'agent-r04', ?1, 'run', NULL, ?3, ?4, NULL)"#,
        )
        .bind(&lineage_id)
        .bind(run_id.to_string())
        .bind(&generation_id)
        .bind(now.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO session_generations
               (id, lineage_id, generation, invocation_owner_key, provider_session_id,
                binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
                workspace_mode, runtime_provider, runtime_model, status, created_at)
               VALUES (?1, ?2, ?3, 'duplicate-owner-r04-engine', NULL, 'binding-r04', NULL, '/',
                       'read_write', 'codex', 'gpt-test', 'active', ?4)"#,
        )
        .bind(&generation_id)
        .bind(&lineage_id)
        .bind(index)
        .bind((now + chrono::Duration::seconds(index)).to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
    }

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);
    recovery.run_startup_repair().await.unwrap();

    let active_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
           FROM session_generations
           WHERE invocation_owner_key = 'duplicate-owner-r04-engine'
             AND status = 'active'"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        active_count, 1,
        "P082-R04 startup repair must leave one active session owner"
    );

    let invalidated_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*)
           FROM session_generations
           WHERE invocation_owner_key = 'duplicate-owner-r04-engine'
             AND status = 'invalidated'
             AND end_reason = 'p082_duplicate_owner_repaired'"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        invalidated_count, 1,
        "P082-R04 startup repair must terminalize duplicate evidence"
    );

    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id)
        .await
        .unwrap();
    let r04 = readbacks
        .iter()
        .find(|row| row.get("scenario_id").and_then(|value| value.as_str()) == Some("P082-R04"))
        .expect("P082-R04 repaired readback");
    assert_eq!(
        r04.get("scenario_status").and_then(|value| value.as_str()),
        Some("repaired")
    );
    assert_eq!(
        r04.get("recovery_projection_integrity")
            .and_then(|value| value.as_str()),
        Some("valid")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_missing_live_handle_falls_back_to_fresh_generation() {
    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;
    use engine::session::fingerprint::{binding_fingerprint, BindingFingerprintInput};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("missing-live-handle.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_missing_live_handle_fixture.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import sys, json, os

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
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "fresh-session-after-missing-live-handle"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})
msg = recv()
with open(os.path.join(cwd, "fresh.json"), "w") as f:
    f.write('{"fresh": true}\n')
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})
msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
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
    let now = Utc::now();
    let fingerprint = binding_fingerprint(&BindingFingerprintInput {
        agent_id: "reuse-agent",
        provider: "claude",
        model: None,
        effort: None,
        prompt: "fallback after missing live handle",
        working_directory: &workspace_root,
        workspace_mode: "read_only",
        worktree_write_enabled: false,
        worktree_strategy: None,
        inputs: &Vec::new(),
        outputs: &Vec::new(),
        backend_profile: None,
        permission_profile: None,
        mcp_servers: &Vec::new(),
        xcode_broker_contract_hash: None,
        xcode_broker_required: false,
        xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false,
        skill_snapshot_hash: None,
        skill_ref: None,
        skill_role: None,
        output_contract: None,
        max_turns: None,
        temperature: None,
    });

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-reuse".into(),
            workflow_title: "Reuse Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: now,
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "reuse_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let lineage = domain::session::SessionLineage {
        id: "lineage-1".into(),
        run_id: run_id.to_string(),
        agent_id: "reuse-agent".into(),
        lineage_id: "proposal-loop".into(),
        session_reuse_scope: "same_agent_family_within_run".into(),
        session_family_id: Some("proposal-loop".into()),
        active_generation_id: Some("generation-1".into()),
        created_at: now,
        closed_at: None,
    };
    sessions::insert_lineage(&pool, &lineage).await.unwrap();
    sessions::insert_generation(
        &pool,
        &domain::session::SessionGeneration {
            id: "generation-1".into(),
            lineage_id: lineage.id.clone(),
            generation: 1,
            invocation_owner_key: "owner".into(),
            provider_session_id: Some("stale-provider-session".into()),
            binding_fingerprint: fingerprint,
            rehydrated_from_checkpoint_artifact_id: None,
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "default".into(),
            status: domain::session::SessionGenerationStatus::Active,
            turn_count: 1,
            estimated_input_tokens: 0,
            latest_cached_input_tokens: None,
            latest_output_tokens: None,
            latest_model_context_window: None,
            cumulative_prompt_tokens: 0,
            cumulative_cost_cents: 0,
            created_at: now,
            last_activity_at: None,
            ended_at: None,
            end_reason: None,
        },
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
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("reuse_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "reuse_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "reuse-agent",
                "provider": "claude",
                "prompt": "fallback after missing live handle",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let updated_lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should still exist");
    let active_generation = sessions::find_active_generation(&pool, &updated_lineage.id)
        .await
        .unwrap()
        .expect("a fresh active generation should exist");
    assert_ne!(active_generation.id, "generation-1");

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions
        .iter()
        .find(|execution| execution.agent_id == "reuse-agent")
        .expect("agent execution should exist");
    assert_eq!(
        execution.session_reuse_disposition.as_deref(),
        Some("fresh_after_transport_error")
    );

    let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        daemon_artifacts
            .iter()
            .any(|artifact| artifact.file_path.ends_with("fresh.json")),
        "fresh artifact missing after missing-live-handle fallback"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_rehydrates_from_checkpointed_generation_and_persists_checkpoint_artifact(
) {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tempdir = tempfile::tempdir().unwrap();
    let workspace_root = tempdir.path().display().to_string();
    let script = tempdir.path().join("acp_checkpoint_resume_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
import sys, json, os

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
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
if msg is None: sys.exit(1)
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "checkpoint-resume-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
if msg is None: sys.exit(1)
artifact = os.path.join(cwd, "resume.json")
with open(artifact, "w") as f:
    f.write('{"ok":true,"mode":"resume"}\n')
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":"Resumed."}}})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":session_id}})

try:
    recv()
except Exception:
    pass

sys.exit(0)
"#).unwrap();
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
    let now = Utc::now();
    let checkpoint_artifact_id = domain::ids::ArtifactId::new().to_string();
    let fingerprint = engine::session::fingerprint::binding_fingerprint(
        &engine::session::fingerprint::BindingFingerprintInput {
            agent_id: "resume-agent",
            provider: "claude",
            model: None,
            effort: None,
            prompt: "resume from checkpoint",
            working_directory: &workspace_root,
            workspace_mode: "read_only",
            worktree_write_enabled: false,
            worktree_strategy: None,
            inputs: &Vec::new(),
            outputs: &Vec::new(),
            backend_profile: None,
            permission_profile: None,
            mcp_servers: &Vec::new(),
            xcode_broker_contract_hash: None,
            xcode_broker_required: false,
            xcode_shim_injection_signal: false,
            requires_xcode_host_execution: false,
            skill_snapshot_hash: None,
            skill_ref: None,
            skill_role: None,
            output_contract: None,
            max_turns: None,
            temperature: None,
        },
    );

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-resume".into(),
            workflow_title: "Resume Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: now,
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "resume_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let lineage = domain::session::SessionLineage {
        id: "lineage-resume".into(),
        run_id: run_id.to_string(),
        agent_id: "resume-agent".into(),
        lineage_id: "proposal-loop".into(),
        session_reuse_scope: "same_agent_family_within_run".into(),
        session_family_id: Some("proposal-loop".into()),
        active_generation_id: None,
        created_at: now,
        closed_at: None,
    };
    sessions::insert_lineage(&pool, &lineage).await.unwrap();
    sessions::insert_generation(
        &pool,
        &domain::session::SessionGeneration {
            id: "generation-checkpoint".into(),
            lineage_id: lineage.id.clone(),
            generation: 1,
            invocation_owner_key: "owner".into(),
            provider_session_id: Some("provider-session".into()),
            binding_fingerprint: fingerprint,
            rehydrated_from_checkpoint_artifact_id: None,
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "default".into(),
            status: domain::session::SessionGenerationStatus::Closed,
            turn_count: 20,
            estimated_input_tokens: 0,
            latest_cached_input_tokens: None,
            latest_output_tokens: None,
            latest_model_context_window: None,
            cumulative_prompt_tokens: 0,
            cumulative_cost_cents: 0,
            created_at: now,
            last_activity_at: None,
            ended_at: Some(now),
            end_reason: Some(format!(
                "budget_compaction_checkpoint:{checkpoint_artifact_id}"
            )),
        },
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
    let executor =
        BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);

    work_queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some("resume_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "resume_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "resume-agent",
                "provider": "claude",
                "prompt": "resume from checkpoint",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "proposal-loop",
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let updated_lineage =
        sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "proposal-loop")
            .await
            .unwrap()
            .expect("lineage should still exist");
    let active_generation = sessions::find_active_generation(&pool, &updated_lineage.id)
        .await
        .unwrap()
        .expect("a resumed active generation should exist");
    assert_eq!(
        active_generation
            .rehydrated_from_checkpoint_artifact_id
            .as_deref(),
        Some(checkpoint_artifact_id.as_str())
    );

    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    let execution = executions
        .iter()
        .find(|execution| execution.agent_id == "resume-agent")
        .expect("agent execution should exist");
    assert_eq!(
        execution.session_reuse_disposition.as_deref(),
        Some("reused_after_resume")
    );
    assert_eq!(
        execution.rehydrated_from_checkpoint_artifact_id.as_deref(),
        Some(checkpoint_artifact_id.as_str())
    );

    let checkpoint_artifact = artifacts::find_by_id(&pool, checkpoint_artifact_id.parse().unwrap())
        .await
        .unwrap()
        .expect("checkpoint artifact should be persisted");
    assert_eq!(
        checkpoint_artifact.report_kind.as_deref(),
        Some("session_checkpoint")
    );
    assert!(std::path::Path::new(&checkpoint_artifact.file_path).exists());
}
