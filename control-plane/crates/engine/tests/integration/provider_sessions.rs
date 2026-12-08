#[tokio::test]
async fn mcp_resolution_persistence_tests() {
    use acp::AcpRuntimeManager;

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

    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = tmp.path().join("artifacts").to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "mcp_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let (work_queue, executor) = executor_and_queue(&pool, Arc::new(AcpRuntimeManager::new()));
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

    let settled = stored_stage(&pool, stage_exec_id).await;
    assert_eq!(settled.status, StageStatus::Failed);
    assert!(
        settled.evidence_packet_json.is_some(),
        "MCP blocked stage should get failed-stage evidence"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_broker_fail_closed_observation_is_persisted_from_acp_sink() {
    use domain::events::DomainEvent;
    use domain::xcode_runtime::{XcodeRuntimeFailureClass, XcodeRuntimeObservation};

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("stdio_only_provider.py");
    // boundary-no-op: only the external provider is a fixture; caller authorization
    // and the production ACP capability-denial/observation path are unchanged.
    let acp = acp_session::runtime(
        &script,
        r#"msg = require("initialize")
with open(__file__ + ".methods", "w") as marker:
    marker.write(msg["method"] + "\n")
reply(msg, {"protocolVersion": 1, "mcpCapabilities": {"http": False}})
"#,
    );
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

    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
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
        acp,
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
                "provider": "claude",
                "backend_profile_id": "xcode_profile",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "xcode_profile",
                "requested_mcp_server_ids": ["xcode"]
            }),
        )
        .await
        .unwrap();

    let result = process_due_item(&executor).await;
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
    assert_eq!(
        std::fs::read_to_string(script.with_file_name("stdio_only_provider.py.methods")).unwrap(),
        "initialize\n",
        "the real ACP initialize probe must reject the stdio-only fixture"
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
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    let now = Utc::now();

    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;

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
            working_directory: "/tmp/ws".into(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "sonnet".into(),
            status: SessionGenerationStatus::Active,
            turn_count: 1,
            created_at: now,
            ..crate::test_records::session_generation()
        },
    )
    .await
    .unwrap();

    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Running);
    execution.session_lineage_id = Some(lineage.id.clone());
    execution.session_generation_id = Some("generation-reset".into());
    agent_executions::insert(&pool, &execution).await.unwrap();

    let handler = make_command_handler(pool.clone());
    fixture_command(
        &handler,
        Command::ResetSession(ResetSessionCmd {
            run_id,
            stage_id: "reset_stage".into(),
        }),
    )
    .await
    .unwrap();

    let stage = stored_stage(&pool, stage_exec_id).await;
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
    use db::repos::projections;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    // Write a Python ACP fixture script.  It speaks the full JSON-RPC 2.0 ACP
    // protocol: initialize → session/new → session/prompt → (optional) session/close.
    // During session/prompt it creates report.json in the cwd it received.
    let script = tmp.path().join("acp_fixture.py");
    let acp = acp_session::runtime(
        &script,
        r#"import os

msg = recv()
if msg is None: sys.exit(1)
reply(msg, {"protocolVersion": 1})

msg = recv()
if msg is None: sys.exit(1)
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "e2e-fixture-session"
reply(msg, {"sessionId": session_id})

msg = recv()
if msg is None: sys.exit(1)
artifact = os.path.join(cwd, "report.json")
with open(artifact, "w") as f:
    f.write('{"summary":"ok"}\n')
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":"Done."}}})
finish_prompt(msg, session_id)

try:
    recv()   # session/close — best-effort
except Exception:
    pass

sys.exit(0)
"#,
    );

    // Insert canonical domain entities.
    // workspace_root points at the tempdir so the executor sends it to the
    // fixture via session/new.params.cwd, and the transport scans it for artifacts.
    let (run_id, stage_exec_id) = seed_workspace_stage(
        &pool,
        &workspace_root,
        ("wf-e2e", "E2E Test Workflow"),
        ("build_stage", "Build Stage"),
    )
    .await;

    // Wire up BackgroundExecutor.
    let (work_queue, executor) = executor_and_queue(&pool, acp);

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
    let processed = process_due_item(&executor).await.unwrap();
    assert!(
        processed,
        "process_next_item must return true when a work item is available"
    );

    // Stage must be settled as Completed.
    let settled = stored_stage(&pool, stage_exec_id).await;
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

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let (idea_id, run_id, stage_exec_id) = new_stage_ids();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "startup_stage".into();
    stage.label = "Startup Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let (work_queue, executor) = executor_and_queue(
        &pool,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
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

    let err = process_due_item(&executor)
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
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("reuse.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_reuse_fixture.py");
    let acp = acp_session::runtime(
        &script,
        r#"import os

msg = recv()
reply(msg, {"protocolVersion": 1})
msg = recv()
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "reuse-engine-session"
reply(msg, {"sessionId": session_id})

msg = recv()
with open(os.path.join(cwd, "first.json"), "w") as f:
    f.write('{"turn": 1}\n')
finish_prompt(msg, session_id)

msg = recv()
with open(os.path.join(cwd, "second.json"), "w") as f:
    f.write('{"turn": 2}\n')
finish_prompt(msg, session_id)

msg = recv()
if msg.get("method") != "session/close":
    sys.exit(1)
sys.exit(0)
"#,
    );

    let (idea_id, run_id, stage_one_id) = new_stage_ids();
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

    let (work_queue, executor) = executor_and_queue(&pool, acp.clone());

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
    assert!(process_due_item(&executor).await.unwrap());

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
async fn advisory_output_repair_records_skip_without_second_provider_prompt() {
    for (provider, family) in [
        ("claude", "claude"),
        ("codex", "codex"),
        ("antigravity_acp", "antigravity"),
    ] {
        assert_advisory_output_repair("lead_orchestrator", false, provider, family).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn advisory_completion_repair_preserves_prompt_artifacts_and_attempted_receipt() {
    for (provider, family) in [
        ("claude", "claude"),
        ("codex", "codex"),
        ("antigravity_acp", "antigravity"),
    ] {
        assert_advisory_output_repair("code_writer", true, provider, family).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn fixture_output_repair_records_retirement_without_second_prompt() {
    for provider in ["fixture", "test", "mock"] {
        assert_advisory_output_repair("lead_orchestrator", false, provider, "fixture").await;
    }
}

#[cfg(unix)]
async fn assert_advisory_output_repair(
    agent_id: &str,
    operator_retry: bool,
    provider: &'static str,
    family: &'static str,
) {
    let tmp = tempfile::tempdir().unwrap();
    let pool = file_backed_test_pool(&tmp.path().join("advisory-repair.sqlite")).await;
    let script = tmp.path().join("advisory_repair.py");
    let peer = r#"import os
msg = recv_strict()
reply(msg, {"protocolVersion":1})
msg = recv_strict()
cwd = msg.get("params",{}).get("cwd")
session_id = "advisory-session"
reply(msg, {"sessionId":session_id})
msg = recv_strict()
with open(os.path.join(cwd,"prompt-count.txt"),"w") as f:
    f.write("1")
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"Required output is missing."}]}}}})
finish_prompt(msg, session_id)
msg = recv()
if msg and msg.get("method") == "session/prompt":
    with open(os.path.join(cwd,"prompt-count.txt"),"w") as f:
        f.write("2")
    sys.exit(3)
"#;
    use acp::adapters::{AcpAdapter, AcpLaunchSpec, AcpSessionNewSpec, LaunchResourceGuard};
    struct NamedAdapter(&'static str, acp::adapters::claude::ClaudeAgentAdapter);
    #[async_trait::async_trait]
    impl AcpAdapter for NamedAdapter {
        fn provider_name(&self) -> &str {
            self.0
        }
        fn prepare_launch_spec(
            &self,
            req: &acp::ExecutionRequest,
            guard: &mut LaunchResourceGuard,
        ) -> anyhow::Result<AcpLaunchSpec> {
            self.1.prepare_launch_spec(req, guard)
        }
        fn prepare_session_new_spec(
            &self,
            req: &acp::ExecutionRequest,
        ) -> anyhow::Result<AcpSessionNewSpec> {
            self.1.prepare_session_new_spec(req)
        }
    }
    acp_session::write_script(&script, peer);
    let adapter_name = if family == "fixture" {
        provider
    } else {
        family
    };
    let acp = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
        NamedAdapter(
            adapter_name,
            acp::adapters::claude::ClaudeAgentAdapter::new_with_binary(script.to_str().unwrap()),
        ),
    )]));
    let (idea_id, run_id, stage_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = run.workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_id, run_id, StageStatus::Running);
    stage.stage_id = "advisory_repair".into();
    stages::insert(&pool, &stage).await.unwrap();
    let output_path = tmp.path().join(".chainworks/summary.json");
    let (queue, executor) = executor_and_queue(&pool, acp);
    queue
        .enqueue(
            WorkItemKind::InvokeAgent,
            Some(run_id),
            Some(stage.stage_id.clone()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": stage.stage_id,
                "stage_execution_id": stage_id.to_string(),
                "agent_id": agent_id,
                "provider": provider,
                "prompt": "Produce summary",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "advisory-repair",
                "caller_principal_id": "test_operator",
                "p088": {
                    "operator_retry_completion_recovery": operator_retry,
                    "preserved_historical_evidence_packet_path": "evidence/previous-attempt.json"
                },
                "declared_outputs": [{
                    "output_name": "implementation_review_summary",
                    "target_path": output_path,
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
    assert!(
        process_due_item(&executor).await.is_err(),
        "missing output must retain its failed queue outcome"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("prompt-count.txt")).unwrap(),
        "1"
    );
    assert!(!output_path.exists());
    let executions = agent_executions::find_by_stage(&pool, stage_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    assert_eq!(executions[0].status, AgentStatus::Failed);
    let event = db::repos::output_contract_repair::get_repair_event_by_agent_execution_id(
        &pool,
        &executions[0].id.to_string(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(event.status, "skipped");
    assert_eq!(event.provider_family, family);
    assert_eq!(event.recommended_next_action, "manual_investigation");
    assert_eq!(event.final_output_settlement, None);
    assert!(!event.repair_budget_consumed);
    let lease = db::repos::output_contract_repair::get_lease_by_key(
        &pool,
        event.lease_id.as_deref().unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        lease.lease_state,
        domain::output_contract_repair::LeaseState::Settled
    );
    assert_eq!(lease.settled_result.as_deref(), Some("skipped_ineligible"));
    let generation_id = executions[0].session_generation_id.as_deref().unwrap();
    let generation = sessions::find_generation_by_id(&pool, generation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(generation.turn_count, 1);
    let started: i64 = sqlite_fixture::scalar!(
        &pool,
        "SELECT COUNT(*) FROM session_events WHERE generation_id=?1 AND event_type='output_contract_repair_started'",
        generation_id,
    );
    assert_eq!(started, 1);
    if operator_retry {
        let readback =
            code_writer_completion_receipts::find_by_execution_id(&pool, executions[0].id)
                .await
                .unwrap()
                .unwrap();
        let receipt = readback.receipt;
        assert!(receipt.completion_turn_attempted);
        assert_eq!(receipt.completion_repair_turn_count, 1);
        assert_eq!(receipt.generic_repair_turn_count, 0);
        assert_eq!(receipt.completion_text_capture_count, 1);
        assert_eq!(receipt.completion_repair_runtime_receipt_id, None);
        assert_eq!(receipt.completion_repair_raw_text_artifact_path, None);
        assert_eq!(
            receipt.repair_materialization_mode.as_deref(),
            Some("staged_per_output")
        );
        let evidence = tmp
            .path()
            .join("evidence/p088")
            .join(executions[0].id.to_string());
        assert!(evidence
            .join("code_writer_completion_repair-1-prompt-redacted.txt")
            .is_file());
        assert!(evidence
            .join("code_writer_completion_repair-1-expected-output-contracts.json")
            .is_file());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn p111_antigravity_invalid_output_preserves_family_and_skips_repair() {
    check_output_contract_repair("antigravity_acp", "antigravity").await;
}

#[cfg(unix)]
async fn check_output_contract_repair(provider: &str, adapter_family: &'static str) {
    use acp::adapters::{
        claude::ClaudeAgentAdapter, AcpAdapter, AcpLaunchSpec, AcpSessionNewSpec,
        LaunchResourceGuard,
    };
    use acp::AcpRuntimeManager;

    assert_eq!(adapter_family, "antigravity");

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("contract-repair.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let output_path = tmp
        .path()
        .join(".chainworks/review/implementation-summary.json");
    std::fs::create_dir_all(output_path.parent().unwrap()).unwrap();

    let script = tmp.path().join("acp_contract_repair_fixture.py");
    acp_session::write_script(
        &script,
        &r#"msg = recv_strict()
reply(msg, {"protocolVersion": 1})
msg = recv_strict()
session_id = "contract-repair-session"
reply(msg, {"sessionId": session_id})

msg = recv_strict()
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":__FIRST_OUTPUT__}]}}}})
finish_prompt(msg, session_id)

msg = recv()
if msg is None or msg.get("method") == "session/close":
    sys.exit(0)
with open("repair-prompt-sent", "w") as marker:
    marker.write("repair")
prompt_text = msg.get("params",{}).get("prompt",[{}])[0].get("text","")
if "Output Contract Repair" not in prompt_text:
    sys.exit(2)
payload = {"status":"code_complete","open_blockers":0,"must_fix":[],"recommended_next_step":"continue"}
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"<<<CHAINWORKS_OUTPUT:implementation_review_summary>>>" + json.dumps(payload) + "<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
finish_prompt(msg, session_id)

msg = recv_strict()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#.replace(
            "__FIRST_OUTPUT__",
            &serde_json::to_string("<<<CHAINWORKS_OUTPUT:implementation_review_summary>>>{}<<<END_CHAINWORKS_OUTPUT>>>")
            .unwrap(),
        ),
    );

    struct NamedRepairFixtureAdapter {
        provider_name: &'static str,
        inner: ClaudeAgentAdapter,
    }

    #[async_trait::async_trait]
    impl AcpAdapter for NamedRepairFixtureAdapter {
        fn provider_name(&self) -> &str {
            self.provider_name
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

    let fixture_adapter = Arc::new(NamedRepairFixtureAdapter {
        provider_name: adapter_family,
        inner: ClaudeAgentAdapter::new_with_binary(script.to_str().unwrap()),
    }) as Arc<dyn acp::adapters::AcpAdapter>;
    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![fixture_adapter]));

    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.clone();
    run.artifact_root = workspace_root.clone();
    runs::insert(&pool, &run).await.unwrap();
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "contract_repair_stage".into();
    stages::insert(&pool, &stage).await.unwrap();

    let (work_queue, executor) = executor_and_queue(&pool, acp.clone());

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
                "provider": provider,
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

    use db::repos::output_contract_repair;
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap();
    assert_eq!(executions.len(), 1);
    assert_ne!(executions[0].status, AgentStatus::Completed);
    let repair = output_contract_repair::get_repair_event_by_agent_execution_id(
        &pool,
        &executions[0].id.to_string(),
    )
    .await
    .unwrap()
    .expect("invalid Antigravity output must leave repair evidence");
    assert_eq!(repair.run_id, run_id.to_string());
    assert_eq!(repair.agent_execution_id, executions[0].id.to_string());
    assert_eq!(repair.provider_family, "antigravity");
    assert_eq!(repair.adapter_family, "antigravity");
    assert_eq!(repair.status, "skipped");
    assert!(!repair.repair_budget_consumed);
    assert!(!repair.fallback_budget_consumed);
    let lease =
        output_contract_repair::get_lease_by_key(&pool, repair.lease_id.as_deref().unwrap())
            .await
            .unwrap()
            .expect("repair evidence must retain a linked lease");
    assert_eq!(lease.repair_event_id, repair.repair_attempt_id);
    assert_eq!(
        lease.lease_state,
        domain::output_contract_repair::LeaseState::Settled
    );
    assert_eq!(lease.settled_result.as_deref(), Some("skipped_ineligible"));
    // boundary-no-op: retain existing settlement evidence semantics;
    // this fixture changes no caller authorization or repair eligibility.
    assert!(!tmp.path().join("repair-prompt-sent").exists());
    assert!(!output_path.exists());
    acp.close_session(&repair.session_generation_id)
        .await
        .unwrap();
}

#[cfg(unix)]
fn read_only_claude_fingerprint(agent_id: &str, prompt: &str, workspace_root: &str) -> String {
    use engine::session::fingerprint::{binding_fingerprint, BindingFingerprintInput};
    binding_fingerprint(&BindingFingerprintInput {
        agent_id,
        provider: "claude",
        model: None,
        effort: None,
        prompt,
        working_directory: workspace_root,
        workspace_mode: "read_only",
        worktree_write_enabled: false,
        worktree_strategy: None,
        inputs: &[],
        outputs: &[],
        backend_profile: None,
        permission_profile: None,
        mcp_servers: &[],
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
    })
}

#[cfg(unix)]
struct BudgetTurn {
    run_id: RunId,
    stage_exec_id: StageExecutionId,
    stage_id: &'static str,
    prompt: &'static str,
    generation: domain::session::SessionGeneration,
}

#[cfg(unix)]
impl BudgetTurn {
    async fn invoke(
        pool: &sqlx::SqlitePool,
        workspace_root: &str,
        meta_root: &std::path::Path,
        acp: Arc<acp::AcpRuntimeManager>,
        (output, workflow_title): (&str, &str),
        stage_id: &'static str,
        prompt: &'static str,
    ) -> Self {
        let (idea_id, run_id, stage_exec_id) = new_stage_ids();

        ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
        runs::insert(
            pool,
            &Run {
                id: run_id,
                idea_id,
                status: RunStatus::Running,
                workflow_id: format!("wf-{output}"),
                workflow_title: workflow_title.into(),
                workspace_root: workspace_root.to_owned(),
                artifact_root: workspace_root.to_owned(),
                chainworks_meta_root: Some(meta_root.to_string_lossy().into_owned()),
                started_at: Utc::now(),
                ..crate::test_records::run()
            },
        )
        .await
        .unwrap();

        let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
        stage.stage_id = stage_id.into();
        stages::insert(pool, &stage).await.unwrap();

        let (work_queue, executor) = executor_and_queue(pool, acp);

        work_queue
            .enqueue(
                db::work_item::WorkItemKind::InvokeAgent,
                Some(run_id),
                Some(stage_id.into()),
                serde_json::json!({
                    "run_id": run_id.to_string(),
                    "stage_id": stage_id,
                    "stage_execution_id": stage_exec_id.to_string(),
                    "agent_id": "budget-agent",
                    "provider": "claude",
                    "prompt": prompt,
                    "declared_outputs": acp_session::output_contract(meta_root, output, "turn"),
                    "session_reuse_scope": "same_agent_family_within_run",
                    "session_family_id": "proposal-loop",
                }),
            )
            .await
            .unwrap();
        assert!(process_due_item(&executor).await.unwrap());

        let lineage =
            sessions::find_lineage_by_run_and_key(pool, &run_id.to_string(), "proposal-loop")
                .await
                .unwrap()
                .expect("lineage should exist after first turn");
        let generation = sessions::find_active_generation(pool, &lineage.id)
            .await
            .unwrap()
            .expect("active generation should exist after first turn");
        Self {
            run_id,
            stage_exec_id,
            stage_id,
            prompt,
            generation,
        }
    }

    async fn follow_up(
        &self,
        pool: &sqlx::SqlitePool,
        workspace_root: &str,
        owner: &str,
    ) -> engine::session::policy::SessionPolicyDecision {
        use engine::session::fingerprint::{invocation_owner_key, InvocationOwnerKeyInput};
        use engine::session::policy::{ensure_policy, SessionPolicyInput};
        let run_id_str = self.run_id.to_string();
        let owner_key = invocation_owner_key(&InvocationOwnerKeyInput {
            run_id: &run_id_str,
            agent_id: "budget-agent",
            stage_lineage_id: self.stage_id,
            task_name: self.stage_id,
            owner_execution_lineage_id: owner,
        });
        let fingerprint = read_only_claude_fingerprint("budget-agent", self.prompt, workspace_root);
        ensure_policy(
            pool,
            SessionPolicyInput {
                run_id: run_id_str,
                agent_id: "budget-agent".into(),
                provider: "claude".into(),
                model: "default".into(),
                working_directory: workspace_root.to_owned(),
                workspace_mode: "read_only".into(),
                session_reuse_scope: Some("same_agent_family_within_run".into()),
                session_family_id: Some("proposal-loop".into()),
                invocation_owner_key: owner_key,
                binding_fingerprint: fingerprint,
            },
        )
        .await
        .unwrap()
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_budget_snapshot_and_next_policy_uses_it() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("budget.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace = tmp.path().canonicalize().unwrap();
    let workspace_root = workspace.to_string_lossy().into_owned();
    let meta_root = workspace.join(".chainworks");
    std::fs::create_dir(&meta_root).unwrap();

    let script = tmp.path().join("acp_budget_fixture.py");
    let acp = acp_session::runtime(
        &script,
        r#"import os

msg = recv()
reply(msg, {"protocolVersion": 1})
msg = recv()
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "budget-engine-session"
reply(msg, {"sessionId": session_id})

msg = recv()
with open(os.path.join(cwd, ".chainworks", "budget.json"), "w") as f:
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
finish_prompt(msg, session_id)

msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#,
    );

    let turn = BudgetTurn::invoke(
        &pool,
        &workspace_root,
        &meta_root,
        acp.clone(),
        ("budget", "Budget Workflow"),
        "budget_stage",
        "budget turn from runtime telemetry",
    )
    .await;
    let generation = &turn.generation;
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

    let decision = turn
        .follow_up(&pool, &workspace_root, "follow-up-owner")
        .await;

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
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("budget-cost.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace = tmp.path().canonicalize().unwrap();
    let workspace_root = workspace.to_string_lossy().into_owned();
    let meta_root = workspace.join(".chainworks");
    std::fs::create_dir(&meta_root).unwrap();

    let script = tmp.path().join("acp_budget_cost_fixture.py");
    let acp = acp_session::runtime(
        &script,
        r#"import os

msg = recv()
reply(msg, {"protocolVersion": 1})
msg = recv()
session_id = "budget-cost-session"
cwd = msg.get("params",{}).get("cwd","/tmp")
reply(msg, {"sessionId": session_id})

msg = recv()
with open(os.path.join(cwd, ".chainworks", "budget-cost.json"), "w") as f:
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
finish_prompt(msg, session_id)

msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#,
    );

    let turn = BudgetTurn::invoke(
        &pool,
        &workspace_root,
        &meta_root,
        acp.clone(),
        ("budget-cost", "Budget Cost Workflow"),
        "budget_cost_stage",
        "budget cost turn from runtime telemetry",
    )
    .await;
    let generation = &turn.generation;
    assert_eq!(generation.cumulative_cost_cents, 600);
    assert_eq!(generation.estimated_input_tokens, 2_000);

    let decision = turn
        .follow_up(&pool, &workspace_root, &turn.stage_exec_id.to_string())
        .await;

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

    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;

    for index in 1..=2 {
        let lineage_id = format!("p082-r04-engine-lineage-{index}");
        let generation_id = format!("p082-r04-engine-generation-{index}");
        sqlite_fixture::execute!(
            &pool,
            r#"INSERT INTO session_lineages
               (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id,
                active_generation_id, created_at, closed_at)
               VALUES (?1, ?2, 'agent-r04', ?1, 'run', NULL, ?3, ?4, NULL)"#,
            &lineage_id,
            run_id.to_string(),
            &generation_id,
            now.to_rfc3339(),
        );
        sqlite_fixture::execute!(
            &pool,
            r#"INSERT INTO session_generations
               (id, lineage_id, generation, invocation_owner_key, provider_session_id,
                binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory,
                workspace_mode, runtime_provider, runtime_model, status, created_at)
               VALUES (?1, ?2, ?3, 'duplicate-owner-r04-engine', NULL, 'binding-r04', NULL, '/',
                       'read_write', 'codex', 'gpt-test', 'active', ?4)"#,
            &generation_id,
            &lineage_id,
            index,
            (now + chrono::Duration::seconds(index)).to_rfc3339(),
        );
    }

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let recovery = RecoveryService::new(pool.clone(), work_queue, events);
    recovery.run_startup_repair().await.unwrap();

    let active_count: i64 = sqlite_fixture::scalar!(
        &pool,
        r#"SELECT COUNT(*)
           FROM session_generations
           WHERE invocation_owner_key = 'duplicate-owner-r04-engine'
             AND status = 'active'"#,
    );
    assert_eq!(
        active_count, 1,
        "P082-R04 startup repair must leave one active session owner"
    );

    let invalidated_count: i64 = sqlite_fixture::scalar!(
        &pool,
        r#"SELECT COUNT(*)
           FROM session_generations
           WHERE invocation_owner_key = 'duplicate-owner-r04-engine'
             AND status = 'invalidated'
             AND end_reason = 'p082_duplicate_owner_repaired'"#,
    );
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
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("missing-live-handle.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_missing_live_handle_fixture.py");
    let acp = acp_session::runtime(
        &script,
        r#"import os

msg = recv()
reply(msg, {"protocolVersion": 1})
msg = recv()
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "fresh-session-after-missing-live-handle"
reply(msg, {"sessionId": session_id})
msg = recv()
with open(os.path.join(cwd, "fresh.json"), "w") as f:
    f.write('{"fresh": true}\n')
finish_prompt(msg, session_id)
msg = recv()
if msg and msg.get("method") == "session/close":
    sys.exit(0)
sys.exit(0)
"#,
    );

    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    let now = Utc::now();
    let fingerprint = read_only_claude_fingerprint(
        "reuse-agent",
        "fallback after missing live handle",
        &workspace_root,
    );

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
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "default".into(),
            status: domain::session::SessionGenerationStatus::Active,
            turn_count: 1,
            created_at: now,
            ..crate::test_records::session_generation()
        },
    )
    .await
    .unwrap();

    let (work_queue, executor) = executor_and_queue(&pool, acp);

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

    assert!(process_due_item(&executor).await.unwrap());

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
    let pool = test_pool().await;
    let tempdir = tempfile::tempdir().unwrap();
    let workspace_root = tempdir.path().display().to_string();
    let script = tempdir.path().join("acp_checkpoint_resume_fixture.py");
    let acp = acp_session::runtime(
        &script,
        r#"import os

msg = recv()
if msg is None: sys.exit(1)
reply(msg, {"protocolVersion": 1})

msg = recv()
if msg is None: sys.exit(1)
cwd = msg.get("params",{}).get("cwd","/tmp")
session_id = "checkpoint-resume-session"
reply(msg, {"sessionId": session_id})

msg = recv()
if msg is None: sys.exit(1)
artifact = os.path.join(cwd, "resume.json")
with open(artifact, "w") as f:
    f.write('{"ok":true,"mode":"resume"}\n')
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":"Resumed."}}})
finish_prompt(msg, session_id)

try:
    recv()
except Exception:
    pass

sys.exit(0)
"#,
    );
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    let now = Utc::now();
    let checkpoint_artifact_id = domain::ids::ArtifactId::new().to_string();
    let fingerprint =
        read_only_claude_fingerprint("resume-agent", "resume from checkpoint", &workspace_root);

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
            working_directory: workspace_root.clone(),
            workspace_mode: "read_only".into(),
            runtime_provider: "claude".into(),
            runtime_model: "default".into(),
            status: domain::session::SessionGenerationStatus::Closed,
            turn_count: 20,
            created_at: now,
            ended_at: Some(now),
            end_reason: Some(format!(
                "budget_compaction_checkpoint:{checkpoint_artifact_id}"
            )),
            ..crate::test_records::session_generation()
        },
    )
    .await
    .unwrap();

    let (work_queue, executor) = executor_and_queue(&pool, acp);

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

    assert!(process_due_item(&executor).await.unwrap());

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
