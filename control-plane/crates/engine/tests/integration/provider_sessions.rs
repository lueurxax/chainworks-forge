fn ps_restore_codex_config(previous: Option<String>) {
    if let Some(prev) = previous { std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", prev); } else { std::env::remove_var("CHAINWORKS_CODEX_CONFIG_PATH"); }
}

async fn ps_enqueue_invoke(work_queue: &WorkQueue, run_id: RunId, stage_id: &str, stage_exec_id: StageExecutionId,
    agent_id: &str, provider: &str, extra: serde_json::Value,
) {
    let mut payload = serde_json::json!({ "run_id": run_id.to_string(), "stage_id": stage_id,
        "task_name": stage_id, "task_inputs": [], "task_outputs": [], "declared_outputs": [],
        "stage_execution_id": stage_exec_id.to_string(), "agent_id": agent_id, "provider": provider, });
    if let (Some(dst), Some(src)) = (payload.as_object_mut(), extra.as_object()) { for (k, v) in src { dst.insert(k.clone(), v.clone()); } }
    work_queue.enqueue(WorkItemKind::InvokeAgent, Some(run_id), Some(stage_id.into()), payload).await.unwrap();
}

async fn ps_insert_stage(pool: &sqlx::PgPool, stage_exec_id: StageExecutionId, run_id: RunId, stage_id: &str) {
    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = stage_id.into();
    stages::insert(pool, &stage).await.unwrap();
    // The queue hands out work of the run's current stage only.
    pg_test_support::execute!(pool, "UPDATE runs SET current_state = $1 WHERE id = $2", stage_id, run_id.to_string());
}

async fn ps_seed_run_stage(pool: &sqlx::PgPool, workspace_root: &str, artifact_root: &str, stage_id: &str) -> (IdeaId, RunId, StageExecutionId) {
    let (idea_id, run_id, stage_exec_id) = new_stage_ids();
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root.to_owned();
    run.artifact_root = artifact_root.to_owned();
    runs::insert(pool, &run).await.unwrap();
    ps_insert_stage(pool, stage_exec_id, run_id, stage_id).await;
    (idea_id, run_id, stage_exec_id)
}

#[allow(clippy::too_many_arguments)]
async fn ps_seed_named_run(pool: &sqlx::PgPool, idea_id: IdeaId, run_id: RunId, workflow_id: String, workflow_title: &str,
    workspace_root: &str, started_at: Option<chrono::DateTime<Utc>>,
) {
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = Run { id: run_id, workflow_id, workflow_title: workflow_title.into(),
        workspace_root: workspace_root.to_owned(), artifact_root: workspace_root.to_owned(),
        ..crate::test_records::test_run(idea_id) };
    if let Some(ts) = started_at { run.started_at = ts; }
    runs::insert(pool, &run).await.unwrap();
}

async fn ps_session_gen_for_key(pool: &sqlx::PgPool, run_id: RunId, lineage_key: &str) -> (domain::session::SessionLineage, domain::session::SessionGeneration) {
    let lineage = sessions::find_lineage_by_run_and_key(pool, &run_id.to_string(), lineage_key).await.unwrap().expect("lineage should exist");
    let generation = sessions::find_active_generation(pool, &lineage.id).await.unwrap().expect("active generation should exist");
    (lineage, generation)
}

async fn ps_insert_lineage_and_gen(pool: &sqlx::PgPool, lineage: &domain::session::SessionLineage, generation: &domain::session::SessionGeneration,) {
    sessions::insert_lineage(pool, lineage).await.unwrap(); sessions::insert_generation(pool, generation).await.unwrap();
}

#[tokio::test]
async fn mcp_resolution_persistence_tests() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap(); let registry_path = tmp.path().join("mcp-config.yaml");
    std::fs::write(&registry_path, "\nmcp:\n  xcode:\n    type: xcode_broker\n").unwrap();
    let _env_guard = CODEX_CONFIG_ENV_LOCK.lock().await; let previous_registry = std::env::var("CHAINWORKS_CODEX_CONFIG_PATH").ok();
    std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", &registry_path);
    let xcode_resolution = engine::mcp::resolve_mcp_servers(&["xcode".to_string()], Some("xcode_profile"), "auggie");
    assert!(xcode_resolution.payloads.iter().any(|p| matches!(p.transport, acp::ResolvedMcpServerTransport::XcodeBrokerIntent { .. })), "fixture registry should resolve xcode to a broker intent");
    let (_idea_id, run_id, stage_exec_id) = ps_seed_run_stage(&pool, &tmp.path().to_string_lossy(), &tmp.path().join("artifacts").to_string_lossy(), "mcp_stage").await;
    let (work_queue, executor) = executor_and_queue(&pool, Arc::new(acp::AcpRuntimeManager::new()));
    ps_enqueue_invoke(&work_queue, run_id, "mcp_stage", stage_exec_id, "mcp-agent", "claude", serde_json::json!({
        "session_reuse_scope": serde_json::Value::Null, "backend_profile_id": "codex_with_missing_mcp",
        "requested_mcp_server_ids": ["missing-extension"]
    })).await;
    let error = process_due_item(&executor).await.expect_err("a blocked MCP resolution fails its invocation");
    ps_restore_codex_config(previous_registry);
    assert_eq!(error.to_string(), "mcp_resolution_blocked");
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap();
    let execution = executions.first().expect("agent execution should persist");
    let observation: serde_json::Value = serde_json::from_str(execution.actual_mcp_observation_json.as_deref().unwrap()).unwrap();
    let settled = stored_stage(&pool, stage_exec_id).await;
    assert_eq!(
        (execution.status.clone(), execution.requested_mcp_extensions_json.as_deref(),
            execution.denied_mcp_extensions_json.as_deref(), execution.mcp_blocking_issues_json.as_deref().unwrap().contains("missing-extension"),
            execution.actual_mcp_extensions_json.as_deref(), execution.actual_mcp_runtime_ids_json.as_deref(),
            &observation["source"], &observation["trust_level"], &observation["actual_equals_predicted"],
            settled.status, settled.evidence_packet_json.is_some(),),
        (AgentStatus::Failed, Some(r#"["missing-extension"]"#), Some(r#"["missing-extension"]"#), true,
            Some("[]"), Some("[]"), &serde_json::json!("mcp_resolution_blocked_before_session_new"),
            &serde_json::json!("authoritative_no_session"), &serde_json::json!(false), StageStatus::Failed, true,));
}

#[cfg(unix)]
#[tokio::test]
async fn xcode_broker_fail_closed_observation_is_persisted_from_acp_sink() {
    use domain::events::DomainEvent;
    use domain::xcode_runtime::{XcodeRuntimeFailureClass, XcodeRuntimeObservation};
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap(); let script = tmp.path().join("stdio_only_provider.py");
    // boundary-no-op: only the external provider is a fixture; caller authorization
    // and the production ACP capability-denial/observation path are unchanged.
    let acp = acp_session::runtime(&script,
        r#"msg = require("initialize")
with open(__file__ + ".methods", "w") as marker:
    marker.write(msg["method"] + "\n")
reply(msg, {"protocolVersion": 1, "mcpCapabilities": {"http": False}})
"#,
    );
    let registry_path = tmp.path().join("mcp-config.yaml");
    std::fs::write(&registry_path, "\nmcp:\n  xcode:\n    type: xcode_broker\n").unwrap();
    let _env_guard = CODEX_CONFIG_ENV_LOCK.lock().await; let previous_registry = std::env::var("CHAINWORKS_CODEX_CONFIG_PATH").ok();
    std::env::set_var("CHAINWORKS_CODEX_CONFIG_PATH", &registry_path);
    let (_idea_id, run_id, stage_exec_id) = ps_seed_run_stage(&pool, &tmp.path().to_string_lossy(), &tmp.path().join("artifacts").to_string_lossy(), "xcode_stage").await;
    let (events, work_queue, orchestrator) = runtime_parts(&pool); let mut event_rx = events.subscribe();
    let executor = BackgroundExecutor::new(pool.clone(), work_queue.clone(), orchestrator, acp, events);
    ps_enqueue_invoke(&work_queue, run_id, "xcode_stage", stage_exec_id, "xcode-agent", "claude", serde_json::json!({ "backend_profile_id": "xcode_profile",
        "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "xcode_profile",
        "requested_mcp_server_ids": ["xcode"]
    })).await;
    let result = process_due_item(&executor).await;
    ps_restore_codex_config(previous_registry);
    let error = result.expect_err("unsupported provider should fail closed");
    assert!(error.to_string().contains("provider_http_mcp_unsupported"), "unexpected error: {error:#}");
    assert_eq!(std::fs::read_to_string(script.with_file_name("stdio_only_provider.py.methods")).unwrap(), "initialize\n", "the real ACP initialize probe must reject the stdio-only fixture");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let DomainEvent::StageStatusChanged { run_id: r, stage_execution_id: s, status } = event_rx.recv().await.unwrap() {
                if r == run_id && s == stage_exec_id { assert_eq!(status, StageStatus::Running); break; } }
        }
    }).await.expect("late Xcode observation append should notify stage subscribers");
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap();
    let execution = executions.first().expect("agent execution should persist");
    let observation: XcodeRuntimeObservation = serde_json::from_str(execution.actual_xcode_runtime_observation_json.as_deref().expect("ACP Xcode sink should persist an observation")).unwrap();
    assert_eq!(observation.mcp_broker_observations.len(), 1);
    let broker_obs = &observation.mcp_broker_observations[0]; let exec_id = execution.id.to_string();
    assert_eq!((broker_obs.backend_start_disposition.as_str(), broker_obs.backend_failure_class.clone(), broker_obs.originating_execution_id.as_deref()),
        ("failed_closed_before_session_new", Some(XcodeRuntimeFailureClass::ProviderHttpMcpUnsupported), Some(exec_id.as_str())));
}

#[tokio::test]
async fn test_reset_session_marks_generation_reset_and_next_policy_is_fresh_after_reset() {
    use domain::commands::ResetSessionCmd;
    use domain::session::{SessionGeneration, SessionGenerationStatus, SessionLineage, SessionReuseDisposition};
    use engine::session::policy::{ensure_policy, SessionPolicyInput};
    let pool = test_pool().await; let (idea_id, run_id, stage_exec_id) = new_stage_ids(); let now = Utc::now();
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    ps_insert_stage(&pool, stage_exec_id, run_id, "reset_stage").await;
    let lineage = SessionLineage { id: "lineage-reset".into(), agent_id: "worker".into(), lineage_id: "worker".into(),
        session_reuse_scope: "same_invocation_owner".into(), active_generation_id: Some("generation-reset".into()),
        created_at: now, closed_at: None, ..crate::test_records::test_lineage(run_id.to_string()) };
    let generation = SessionGeneration { id: "generation-reset".into(), lineage_id: lineage.id.clone(), generation: 1,
        invocation_owner_key: "owner".into(), provider_session_id: Some("provider-session".into()),
        binding_fingerprint: "fingerprint".into(), working_directory: "/tmp/ws".into(),
        workspace_mode: "read_only".into(), runtime_provider: "claude".into(), runtime_model: "sonnet".into(),
        turn_count: 1, created_at: now, ..crate::test_records::test_generation() };
    ps_insert_lineage_and_gen(&pool, &lineage, &generation).await;
    let mut execution = make_agent_execution(stage_exec_id, AgentStatus::Running);
    execution.session_lineage_id = Some(lineage.id.clone());
    execution.session_generation_id = Some("generation-reset".into());
    agent_executions::insert(&pool, &execution).await.unwrap();
    fixture_command(&make_command_handler(pool.clone()), Command::ResetSession(ResetSessionCmd { run_id, stage_id: "reset_stage".into() })).await.unwrap();
    let lineage_after = sessions::find_lineage_by_run_and_key(&pool, &run_id.to_string(), "worker").await.unwrap().unwrap();
    let generations = sessions::list_generations_for_lineage(&pool, &lineage.id).await.unwrap();
    let decision = ensure_policy(&pool, SessionPolicyInput {
        run_id: run_id.to_string(), agent_id: "worker".into(), provider: "claude".into(), model: "sonnet".into(),
        working_directory: "/tmp/ws".into(), workspace_mode: "read_only".into(),
        session_reuse_scope: Some("same_invocation_owner".into()), session_family_id: None,
        invocation_owner_key: "new-owner".into(), binding_fingerprint: "fingerprint".into(), }).await.unwrap();
    assert_eq!(
        (stored_stage(&pool, stage_exec_id).await.status, lineage_after.active_generation_id.is_none(), generations[0].status.clone(), generations[0].end_reason.as_deref(), decision.disposition),
        (StageStatus::Pending, true, SessionGenerationStatus::Reset, Some("operator_reset"), SessionReuseDisposition::FreshAfterReset));
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_end_to_end_with_fixture_binary() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap(); let workspace_root = tmp.path().to_string_lossy().into_owned();
    let acp = envelope_fixture_runtime(tmp.path(), "acp_fixture.py", "e2e-fixture-session", "report");
    let (run_id, stage_exec_id, _) = seed_api_invocation(&pool, &workspace_root, ("build_stage", "fixture-agent"), Some(("report", "report_v1", &["summary"])),
        serde_json::json!({ "session_reuse_scope": serde_json::Value::Null }),).await;
    let (_work_queue, executor) = executor_and_queue(&pool, acp);
    assert!(process_due_item(&executor).await.unwrap(), "process_next_item must return true when a work item is available");
    // The accepted output queues its own continuation, and that settles the stage.
    assert!(process_due_item(&executor).await.unwrap(), "the accepted output must queue a continuation");
    assert_eq!(stored_stage(&pool, stage_exec_id).await.status, StageStatus::Completed, "stage must be Completed after successful ACP session");
    let persisted = db::repos::artifacts::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(persisted.len(), 1, "exactly one artifact must be persisted (the report the fixture returned)");
    let art = &persisted[0]; let stage_rows = projections::list_stages_projection(&pool, &run_id.to_string()).await.unwrap();
    let stage_proj = stage_rows.iter().find(|s| s.stage_id == "build_stage").expect("build_stage must appear in stage projection after rebuild");
    assert_eq!(
        (art.file_path == format!("chainworks://runs/{run_id}/workflow-outputs/1/report"), art.format.to_string().as_str(), art.contract_id.as_str(), stage_proj.status.as_str(), stage_proj.has_artifacts),
        (true, "json", "report_v1", StageStatus::Completed.to_string().as_str(), true));
}

#[tokio::test]
async fn test_invoke_agent_startup_error_marks_agent_execution_failed() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap();
    let (run_id, stage_exec_id) = seed_workspace_stage(&pool, &tmp.path().to_string_lossy(), ("wf-test", "Test Workflow"), ("startup_stage", "Startup Stage")).await;
    let (work_queue, executor) = executor_and_queue(&pool, Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])));
    ps_enqueue_invoke(&work_queue, run_id, "startup_stage", stage_exec_id, "startup-agent", "missing-provider", serde_json::json!({ "session_reuse_scope": serde_json::Value::Null })).await;
    let err = process_due_item(&executor).await.expect_err("missing provider should fail ACP startup");
    assert!(err.to_string().contains("No adapter registered for provider 'missing-provider'"), "unexpected error: {err}");
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap();
    let execution = executions.first().expect("agent execution should be inserted before ACP startup");
    let queued = work_items::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        (execution.status.clone(), execution.completed_at.is_some(), queued.iter().any(|i| i.kind == WorkItemKind::AdvanceRun && i.status == WorkItemStatus::Pending)),
        (AgentStatus::Failed, true, true));
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_reuses_live_session_generation_end_to_end() {
    let tmp = tempfile::tempdir().unwrap(); let pool = file_backed_test_pool(&tmp.path().join("reuse.sqlite")).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let acp = acp_session::runtime(&tmp.path().join("acp_reuse_fixture.py"),
        r#"msg = recv()
reply(msg, {"protocolVersion": 1})
msg = recv()
session_id = "reuse-engine-session"
reply(msg, {"sessionId": session_id})
msg = require("session/prompt")
finish_prompt(msg, session_id)
msg = require("session/prompt")
finish_prompt(msg, session_id)
msg = recv()
if msg.get("method") != "session/close":
    sys.exit(1)
sys.exit(0)
"#,
    );
    let (idea_id, run_id, stage_one_id) = new_stage_ids(); let stage_two_id = StageExecutionId::new();
    ps_seed_named_run(&pool, idea_id, run_id, "wf-reuse".into(), "Reuse Workflow", &workspace_root, None).await;
    freeze_empty_output_fixture_tasks(&pool, run_id, &[("reuse_stage_1", "reuse-agent"), ("reuse_stage_2", "reuse-agent")]).await;
    ps_insert_stage(&pool, stage_one_id, run_id, "reuse_stage_1").await;
    let (work_queue, executor) = executor_and_queue(&pool, acp.clone());
    let payload = serde_json::json!({ "prompt": "reuse turn",
        "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "proposal-loop", });
    ps_enqueue_invoke(&work_queue, run_id, "reuse_stage_1", stage_one_id, "reuse-agent", "claude", payload.clone()).await;
    assert!(process_due_item(&executor).await.unwrap());
    let (lineage, generation) = ps_session_gen_for_key(&pool, run_id, "proposal-loop").await;
    assert_eq!((generation.turn_count, generation.provider_session_id.as_deref()), (1, Some("reuse-engine-session")));
    ps_insert_stage(&pool, stage_two_id, run_id, "reuse_stage_2").await;
    ps_enqueue_invoke(&work_queue, run_id, "reuse_stage_2", stage_two_id, "reuse-agent", "claude", payload).await;
    for _ in 0..8 {
        if !agent_executions::find_by_stage(&pool, stage_two_id).await.unwrap().is_empty() { break; }
        assert!(process_due_item(&executor).await.unwrap(), "executor should process queued coordination or invoke work before the second turn");
    }
    let second_turn = agent_executions::find_by_stage(&pool, stage_two_id).await.unwrap().pop().expect("the second turn runs");
    let active = sessions::find_active_generation(&pool, &lineage.id).await.unwrap().expect("active generation should still exist after second turn");
    assert_eq!((active.id.as_str(), active.turn_count, second_turn.status, second_turn.session_generation_id.as_deref()),
        (generation.id.as_str(), 2, AgentStatus::Completed, Some(generation.id.as_str())));
    acp.close_session(&generation.id).await.unwrap();
}

#[cfg(unix)]
fn read_only_claude_fingerprint(agent_id: &str, prompt: &str, workspace_root: &str) -> String {
    use engine::session::fingerprint::{binding_fingerprint, BindingFingerprintInput};
    binding_fingerprint(&BindingFingerprintInput { agent_id, provider: "claude", model: None, effort: None, prompt, working_directory: workspace_root,
        workspace_mode: "read_only", worktree_write_enabled: false, worktree_strategy: None,
        inputs: &[], outputs: &[], backend_profile: None, permission_profile: None, mcp_servers: &[],
        xcode_broker_contract_hash: None, xcode_broker_required: false, xcode_shim_injection_signal: false,
        requires_xcode_host_execution: false, skill_snapshot_hash: None, skill_ref: None, skill_role: None,
        output_contract: None, max_turns: None, temperature: None, })
}

#[cfg(unix)]
struct BudgetTurn { run_id: RunId, stage_exec_id: StageExecutionId, stage_id: &'static str,
    prompt: &'static str, generation: domain::session::SessionGeneration,
}

#[cfg(unix)]
impl BudgetTurn {
    async fn invoke(pool: &sqlx::PgPool, workspace_root: &str, acp: Arc<acp::AcpRuntimeManager>,
        (output, workflow_title): (&str, &str), stage_id: &'static str, prompt: &'static str,
    ) -> Self {
        let (idea_id, run_id, stage_exec_id) = new_stage_ids();
        ps_seed_named_run(pool, idea_id, run_id, format!("wf-{output}"), workflow_title, workspace_root, None).await;
        freeze_empty_output_fixture_tasks(pool, run_id, &[(stage_id, "budget-agent")]).await;
        ps_insert_stage(pool, stage_exec_id, run_id, stage_id).await;
        let (work_queue, executor) = executor_and_queue(pool, acp);
        ps_enqueue_invoke(&work_queue, run_id, stage_id, stage_exec_id, "budget-agent", "claude", serde_json::json!({
            "prompt": prompt,
            "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "proposal-loop",
        })).await;
        assert!(process_due_item(&executor).await.unwrap());
        let (_lineage, generation) = ps_session_gen_for_key(pool, run_id, "proposal-loop").await;
        Self { run_id, stage_exec_id, stage_id, prompt, generation } }

    async fn follow_up(&self, pool: &sqlx::PgPool, workspace_root: &str, owner: &str) -> engine::session::policy::SessionPolicyDecision {
        use engine::session::fingerprint::{invocation_owner_key, InvocationOwnerKeyInput};
        use engine::session::policy::{ensure_policy, SessionPolicyInput};
        let run_id_str = self.run_id.to_string();
        let owner_key = invocation_owner_key(&InvocationOwnerKeyInput { run_id: &run_id_str, agent_id: "budget-agent", stage_lineage_id: self.stage_id,
            task_name: self.stage_id, owner_execution_lineage_id: owner, });
        ensure_policy(pool, SessionPolicyInput { run_id: run_id_str, agent_id: "budget-agent".into(), provider: "claude".into(), model: "default".into(),
            working_directory: workspace_root.to_owned(), workspace_mode: "read_only".into(),
            session_reuse_scope: Some("same_agent_family_within_run".into()), session_family_id: Some("proposal-loop".into()),
            invocation_owner_key: owner_key, binding_fingerprint: read_only_claude_fingerprint("budget-agent", self.prompt, workspace_root),
        }).await.unwrap()
    }
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn ps_run_budget_usage_turn(db_name: &str, script_name: &str, session_id: &str, output: &'static str, workflow_title: &'static str,
    stage_id: &'static str, prompt: &'static str, usage_json: &str,
) -> (tempfile::TempDir, sqlx::PgPool, String, Arc<acp::AcpRuntimeManager>, BudgetTurn) {
    let tmp = tempfile::tempdir().unwrap(); let pool = file_backed_test_pool(&tmp.path().join(db_name)).await;
    let workspace = tmp.path().canonicalize().unwrap(); let workspace_root = workspace.to_string_lossy().into_owned();
    let script_src = format!(
        r#"msg = recv()
reply(msg, {{"protocolVersion": 1}})
msg = recv()
session_id = "{session_id}"
reply(msg, {{"sessionId": session_id}})
msg = recv()
send({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"kind":"usage","usage":{usage_json}}}}}}})
finish_prompt(msg, session_id)
msg = recv()
sys.exit(0)
"#
    );
    let acp = acp_session::runtime(&tmp.path().join(script_name), &script_src);
    let turn = BudgetTurn::invoke(&pool, &workspace_root, acp.clone(), (output, workflow_title), stage_id, prompt).await;
    (tmp, pool, workspace_root, acp, turn)
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_budget_snapshot_and_next_policy_uses_it() {
    let (_tmp, pool, workspace_root, acp, turn) = ps_run_budget_usage_turn(
        "budget.sqlite", "acp_budget_fixture.py", "budget-engine-session", "budget", "Budget Workflow", "budget_stage", "budget turn from runtime telemetry",
        r#"{"input_tokens":60000,"cached_input_tokens":6000,"output_tokens":1200,"model_context_window":200000}"#,
    ).await;
    let g = &turn.generation; let decision = turn.follow_up(&pool, &workspace_root, "follow-up-owner").await;
    assert_eq!(
        (g.turn_count, g.estimated_input_tokens, g.latest_cached_input_tokens, g.latest_output_tokens,
            g.latest_model_context_window, g.cumulative_prompt_tokens, g.last_activity_at.is_some(),
            g.provider_session_id.as_deref(), decision.disposition, decision.should_reuse_live_session,
            decision.generation.rehydrated_from_checkpoint_artifact_id.is_some(),),
        (1, 60_000, Some(6_000), Some(1_200), Some(200_000), 60_000, true, Some("budget-engine-session"), domain::session::SessionReuseDisposition::ReusedAfterResume, false, true)
    );
    acp.close_session(&g.id).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_runtime_cost_and_next_policy_invalidates_on_cost_budget() {
    let (_tmp, pool, workspace_root, acp, turn) = ps_run_budget_usage_turn(
        "budget-cost.sqlite", "acp_budget_cost_fixture.py", "budget-cost-session", "budget-cost", "Budget Cost Workflow",
        "budget_cost_stage", "budget cost turn from runtime telemetry",
        r#"{"cost_cents":600,"input_tokens":2000,"cached_input_tokens":1000,"output_tokens":200,"model_context_window":200000}"#,
    ).await;
    let decision = turn.follow_up(&pool, &workspace_root, &turn.stage_exec_id.to_string()).await;
    assert_eq!((turn.generation.cumulative_cost_cents, turn.generation.estimated_input_tokens, decision.disposition, decision.should_reuse_live_session),
        (600, 2_000, domain::session::SessionReuseDisposition::FreshAfterBudget, false));
    acp.close_session(&turn.generation.id).await.unwrap();
}

#[tokio::test]
async fn p082_r04_startup_repair_invalidates_duplicate_active_session_owner() {
    let pool = test_pool().await; let (idea_id, run_id, now) = (IdeaId::new(), RunId::new(), Utc::now());
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    for index in 1..=2 {
        let (lineage_id, generation_id) = (format!("p082-r04-engine-lineage-{index}"), format!("p082-r04-engine-generation-{index}"));
        pg_test_support::execute!(&pool,
            "INSERT INTO session_lineages (id, run_id, agent_id, lineage_id, session_reuse_scope, session_family_id, active_generation_id, created_at, closed_at) VALUES ($1, $2, 'agent-r04', $1, 'run', NULL, $3, $4, NULL)",
            &lineage_id, run_id.to_string(), &generation_id, now.to_rfc3339(),);
        pg_test_support::execute!(&pool,
            "INSERT INTO session_generations (id, lineage_id, generation, invocation_owner_key, provider_session_id, binding_fingerprint, rehydrated_from_checkpoint_artifact_id, working_directory, workspace_mode, runtime_provider, runtime_model, status, created_at) VALUES ($1, $2, $3, 'duplicate-owner-r04-engine', NULL, 'binding-r04', NULL, '/', 'read_write', 'codex', 'gpt-test', 'active', $4)",
            &generation_id, &lineage_id, index, (now + chrono::Duration::seconds(index)).to_rfc3339(),);
    }
    RecoveryService::new(pool.clone(), WorkQueue::new(pool.clone()), event_bus::new_bus(64)).run_startup_repair().await.unwrap();
    let active_count: i64 = pg_test_support::scalar!(&pool, "SELECT COUNT(*) FROM session_generations WHERE invocation_owner_key = 'duplicate-owner-r04-engine' AND status = 'active'");
    let invalidated_count: i64 = pg_test_support::scalar!(&pool, "SELECT COUNT(*) FROM session_generations WHERE invocation_owner_key = 'duplicate-owner-r04-engine' AND status = 'invalidated' AND end_reason = 'p082_duplicate_owner_repaired'");
    let readbacks = db::repos::p082_recovery_matrix::readbacks_for_run(&pool, run_id).await.unwrap();
    let r04 = readbacks.iter().find(|row| row.get("scenario_id").and_then(|v| v.as_str()) == Some("P082-R04")).expect("P082-R04 repaired readback");
    assert_eq!(
        (active_count, invalidated_count, r04.get("scenario_status").and_then(|v| v.as_str()), r04.get("recovery_projection_integrity").and_then(|v| v.as_str())),
        (1, 1, Some("repaired"), Some("valid")));
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_missing_live_handle_falls_back_to_fresh_generation() {
    let tmp = tempfile::tempdir().unwrap(); let pool = file_backed_test_pool(&tmp.path().join("missing-live-handle.sqlite")).await;
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let acp = acp_session::runtime(&tmp.path().join("acp_missing_live_handle_fixture.py"),
        r#"msg = recv()
reply(msg, {"protocolVersion": 1})
msg = recv()
session_id = "fresh-session-after-missing-live-handle"
reply(msg, {"sessionId": session_id})
msg = recv()
finish_prompt(msg, session_id)
msg = recv()
sys.exit(0)
"#,
    );
    let (idea_id, run_id, stage_exec_id) = new_stage_ids(); let now = Utc::now();
    let fingerprint = read_only_claude_fingerprint("reuse-agent", "fallback after missing live handle", &workspace_root);
    ps_seed_named_run(&pool, idea_id, run_id, "wf-reuse".into(), "Reuse Workflow", &workspace_root, Some(now)).await;
    freeze_empty_output_fixture_tasks(&pool, run_id, &[("reuse_stage", "reuse-agent")]).await;
    ps_insert_stage(&pool, stage_exec_id, run_id, "reuse_stage").await;
    let lineage = domain::session::SessionLineage { id: "lineage-1".into(), agent_id: "reuse-agent".into(), session_family_id: Some("proposal-loop".into()),
        active_generation_id: Some("generation-1".into()), created_at: now, closed_at: None, ..crate::test_records::test_lineage(run_id.to_string()) };
    let generation = domain::session::SessionGeneration {
        id: "generation-1".into(), lineage_id: lineage.id.clone(), generation: 1, invocation_owner_key: "owner".into(),
        provider_session_id: Some("stale-provider-session".into()), binding_fingerprint: fingerprint,
        working_directory: workspace_root.clone(), workspace_mode: "read_only".into(),
        runtime_provider: "claude".into(), runtime_model: "default".into(), turn_count: 1, created_at: now,
        ..crate::test_records::test_generation() };
    ps_insert_lineage_and_gen(&pool, &lineage, &generation).await;
    let (work_queue, executor) = executor_and_queue(&pool, acp);
    ps_enqueue_invoke(&work_queue, run_id, "reuse_stage", stage_exec_id, "reuse-agent", "claude", serde_json::json!({
        "prompt": "fallback after missing live handle",
        "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "proposal-loop",
    })).await;
    assert!(process_due_item(&executor).await.unwrap());
    let (_updated_lineage, active_generation) = ps_session_gen_for_key(&pool, run_id, "proposal-loop").await;
    assert_ne!(active_generation.id, "generation-1");
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap();
    let execution = executions.iter().find(|e| e.agent_id == "reuse-agent").expect("agent execution should exist");
    assert_eq!((execution.session_reuse_disposition.as_deref(), execution.status.clone(), active_generation.turn_count, active_generation.provider_session_id.as_deref()),
        (Some("fresh_after_transport_error"), AgentStatus::Completed, 1, Some("fresh-session-after-missing-live-handle")), "the fallback turn must run in the fresh session");
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_rehydrates_from_checkpointed_generation_and_persists_checkpoint_artifact() {
    let pool = test_pool().await; let tempdir = tempfile::tempdir().unwrap(); let workspace_root = tempdir.path().display().to_string();
    let acp = acp_session::runtime(&tempdir.path().join("acp_checkpoint_resume_fixture.py"),
        r#"msg = recv()
if msg is None: sys.exit(1)
reply(msg, {"protocolVersion": 1})
msg = recv()
if msg is None: sys.exit(1)
session_id = "checkpoint-resume-session"
reply(msg, {"sessionId": session_id})
msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":"Resumed."}}})
finish_prompt(msg, session_id)
try:
    recv()
except Exception:
    pass
sys.exit(0)
"#,
    );
    let (idea_id, run_id, stage_exec_id) = new_stage_ids(); let now = Utc::now(); let checkpoint_artifact_id = domain::ids::ArtifactId::new().to_string();
    let fingerprint = read_only_claude_fingerprint("resume-agent", "resume from checkpoint", &workspace_root);
    ps_seed_named_run(&pool, idea_id, run_id, "wf-resume".into(), "Resume Workflow", &workspace_root, Some(now)).await;
    freeze_empty_output_fixture_tasks(&pool, run_id, &[("resume_stage", "resume-agent")]).await;
    ps_insert_stage(&pool, stage_exec_id, run_id, "resume_stage").await;
    let lineage = domain::session::SessionLineage {
        id: "lineage-resume".into(), agent_id: "resume-agent".into(), session_family_id: Some("proposal-loop".into()),
        created_at: now, closed_at: None, ..crate::test_records::test_lineage(run_id.to_string()) };
    let generation = domain::session::SessionGeneration {
        id: "generation-checkpoint".into(), lineage_id: lineage.id.clone(), generation: 1, invocation_owner_key: "owner".into(),
        provider_session_id: Some("provider-session".into()), binding_fingerprint: fingerprint,
        working_directory: workspace_root.clone(), workspace_mode: "read_only".into(), runtime_provider: "claude".into(), runtime_model: "default".into(),
        status: domain::session::SessionGenerationStatus::Closed, turn_count: 20, created_at: now,
        ended_at: Some(now), end_reason: Some(format!("budget_compaction_checkpoint:{checkpoint_artifact_id}")),
        ..crate::test_records::session_generation() };
    ps_insert_lineage_and_gen(&pool, &lineage, &generation).await;
    let (work_queue, executor) = executor_and_queue(&pool, acp);
    ps_enqueue_invoke(&work_queue, run_id, "resume_stage", stage_exec_id, "resume-agent", "claude", serde_json::json!({
        "prompt": "resume from checkpoint", "session_reuse_scope": "same_agent_family_within_run", "session_family_id": "proposal-loop",
    })).await;
    assert!(process_due_item(&executor).await.unwrap());
    let (_updated_lineage, active_generation) = ps_session_gen_for_key(&pool, run_id, "proposal-loop").await;
    let executions = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap();
    let execution = executions.iter().find(|e| e.agent_id == "resume-agent").expect("agent execution should exist");
    let checkpoint_artifact = artifacts::find_by_id(&pool, checkpoint_artifact_id.parse().unwrap()).await.unwrap().expect("checkpoint artifact should be persisted");
    assert_eq!(
        (active_generation.rehydrated_from_checkpoint_artifact_id.as_deref(),
            execution.session_reuse_disposition.as_deref(), execution.rehydrated_from_checkpoint_artifact_id.as_deref(),
            checkpoint_artifact.report_kind.as_deref(), std::path::Path::new(&checkpoint_artifact.file_path).exists(),),
        (Some(checkpoint_artifact_id.as_str()), Some("reused_after_resume"), Some(checkpoint_artifact_id.as_str()), Some("session_checkpoint"), true));
}
