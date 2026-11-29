#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_undeclared_envelope_output_as_generic_artifact() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();

    let script = tmp.path().join("acp_envelope_undeclared_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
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
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
if msg is None: sys.exit(1)
session_id = "undeclared-envelope-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"<<<CHAINWORKS_OUTPUT:stdout_only_report>>>{\"summary\":\"ok\"}<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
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

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-undeclared-envelope".into(),
            workflow_title: "Undeclared Envelope Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "undeclared_stage".into();
    stage.label = "Undeclared Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
            Some("undeclared_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "undeclared_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "claude",
                "session_reuse_scope": serde_json::Value::Null,
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let persisted_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    let artifact = persisted_artifacts
        .iter()
        .find(|artifact| artifact.name == "stdout_only_report")
        .expect("undeclared envelope output should persist as a generic artifact");
    assert_eq!(artifact.contract_id, "claude.output");
    assert!(std::path::Path::new(&artifact.file_path).is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_persists_declared_machine_artifact_under_normalized_name() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let target_path = tmp.path().join("proposal_review_summary.json");

    let script = tmp.path().join("acp_normalized_name_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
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
    try:
        return json.loads(stripped)
    except json.JSONDecodeError:
        return None

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":1}})

msg = recv()
if msg is None: sys.exit(1)
session_id = "normalized-name-session"
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":session_id}})

msg = recv()
if msg is None: sys.exit(1)
send({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{"type":"text","text":"<<<CHAINWORKS_OUTPUT:review_alias>>>{\"summary\":\"ok\"}<<<END_CHAINWORKS_OUTPUT>>>"}]}}}})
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

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-normalized-name".into(),
            workflow_title: "Normalized Name Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "normalized_stage".into();
    stage.label = "Normalized Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
            Some("normalized_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "normalized_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "claude",
                "session_reuse_scope": serde_json::Value::Null,
                "declared_outputs": [{
                    "output_name": "review_alias",
                    "target_path": target_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "proposal_review_v1",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "proposal_review_summary",
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": ["summary"]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let persisted_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    let artifact = persisted_artifacts
        .iter()
        .find(|artifact| artifact.contract_id == "proposal_review_v1")
        .expect("declared output should persist");
    assert_eq!(artifact.name, "proposal_review_summary");
    assert!(artifact.file_path.ends_with("proposal_review_summary.json"));
}

#[cfg(unix)]
#[tokio::test]
async fn proposal_057_invoke_agent_imports_declared_contract_output_into_active_index() {
    use acp::{AcpRuntimeManager, ExecutionRequest, ExecutionResult};
    use domain::agent::AgentStatus;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    struct P057FixtureAdapter;

    #[async_trait::async_trait]
    impl acp::adapters::AcpAdapter for P057FixtureAdapter {
        fn provider_name(&self) -> &str {
            "fixture"
        }

        async fn open_session(
            &self,
            _req: &ExecutionRequest,
        ) -> anyhow::Result<acp::adapters::OpenedAcpAdapterSession> {
            anyhow::bail!("P057 fixture adapter does not provide reusable sessions")
        }

        async fn execute(&self, req: ExecutionRequest) -> anyhow::Result<ExecutionResult> {
            Ok(ExecutionResult {
                agent_execution_id: AgentExecutionId::new(),
                status: AgentStatus::Completed,
                artifact_paths: Vec::new(),
                discovered_artifacts: vec![acp::DiscoveredArtifact {
                    name: "prepush_review_report".into(),
                    content: br#"{"status":"pass"}"#.to_vec(),
                    source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
                }],
                pre_prompt_expected_outputs: Vec::new(),
                completion_text_capture: Default::default(),
                transcript_text: Some(
                    r#"<<<CHAINWORKS_OUTPUT:prepush_review_report>>>{"status":"pass"}<<<END_CHAINWORKS_OUTPUT>>>"#
                        .into(),
                ),
                cost_cents: None,
                usage: None,
                provider_session_id: Some("p057-fixture-session".into()),
                reused_existing_session: false,
                session_generation_id: req.session_generation_id,
                mcp_observation: None,
                actual_mcp_extensions: Vec::new(),
                actual_mcp_runtime_ids: Vec::new(),
                mcp_session_startup_latency_ms: None,
                xcode_shim_warning_events: Vec::new(),
                close_diagnostic: None,
                provider_session_store_capture: None,
                provider_session_store_recovery: None,
                acp_pre_initialize_local_latency_ms: None,
                acp_initialize_latency_ms: None,
                acp_session_new_latency_ms: None,
                acp_prompt_duration_ms: None,
                acp_pre_prompt_metadata_latency_ms: None,
                acp_pre_prompt_metadata_timeout: false,
                acp_pre_prompt_metadata_digest_bytes: 0,
                legacy_broad_discovery_snapshot: None,
                runtime_receipt: None,
                runtime_tool_path_preflight_json: None,
            })
        }
    }

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let target_path = tmp.path().join("review/prepush.json");
    std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();

    let fixture_adapter = Arc::new(P057FixtureAdapter) as Arc<dyn acp::adapters::AcpAdapter>;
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
            workflow_id: "wf-p057-contract-import".into(),
            workflow_title: "P057 Contract Import Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            current_state: Some("state_review".into()),
            chainworks_meta_root: Some(
                tmp.path()
                    .join(".chainworks")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "review_stage".into();
    stage.label = "Review Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
            Some("review_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "fixture",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "fixture-agent",
                "declared_outputs": [{
                    "output_name": "prepush_review_report",
                    "target_path": target_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "prepush_review_v1",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prepush_review_report",
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": ["status"]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let canonical = artifact_contracts::canonical_contract_field(
        &pool,
        run_id,
        "prepush_review_report",
        "status",
    )
    .await
    .unwrap();
    assert_eq!(canonical, Some(serde_json::json!("pass")));

    let projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("P057 run-state projection");
    assert_eq!(
        projection.active_index_json["contracts"]["prepush_review_v1"]["status"],
        "pass"
    );
    assert_eq!(
        projection.active_index_json["contracts"]["prepush_review_v1"]["source_stage_execution_id"],
        stage_exec_id.to_string()
    );
    assert!(tmp
        .path()
        .join(".chainworks/artifacts/active-index.json")
        .exists());
    assert!(tmp.path().join(".chainworks/state/run-state.json").exists());
}

#[tokio::test]
async fn proposal_057_failed_provider_result_settles_valid_outputs_by_degraded_policy() {
    use acp::{AcpRuntimeManager, ExecutionRequest, ExecutionResult};
    use domain::agent::{AgentFailureKind, AgentOutputSettlement};
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    struct P057FailedFixtureAdapter;

    #[async_trait::async_trait]
    impl acp::adapters::AcpAdapter for P057FailedFixtureAdapter {
        fn provider_name(&self) -> &str {
            "failed_fixture"
        }

        async fn open_session(
            &self,
            _req: &ExecutionRequest,
        ) -> anyhow::Result<acp::adapters::OpenedAcpAdapterSession> {
            anyhow::bail!("P057 failed fixture adapter does not provide reusable sessions")
        }

        async fn execute(&self, req: ExecutionRequest) -> anyhow::Result<ExecutionResult> {
            Ok(ExecutionResult {
                agent_execution_id: AgentExecutionId::new(),
                status: AgentStatus::Failed,
                artifact_paths: Vec::new(),
                discovered_artifacts: vec![acp::DiscoveredArtifact {
                    name: "prepush_review_report".into(),
                    content: br#"{"status":"pass"}"#.to_vec(),
                    source_path: None,
                    source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
                }],
                pre_prompt_expected_outputs: Vec::new(),
                completion_text_capture: Default::default(),
                transcript_text: Some(
                    "provider quota limit reached after producing valid structured output".into(),
                ),
                cost_cents: None,
                usage: None,
                provider_session_id: Some("p057-failed-fixture-session".into()),
                reused_existing_session: false,
                session_generation_id: req.session_generation_id,
                mcp_observation: None,
                actual_mcp_extensions: Vec::new(),
                actual_mcp_runtime_ids: Vec::new(),
                mcp_session_startup_latency_ms: None,
                xcode_shim_warning_events: Vec::new(),
                close_diagnostic: None,
                provider_session_store_capture: None,
                provider_session_store_recovery: None,
                acp_pre_initialize_local_latency_ms: None,
                acp_initialize_latency_ms: None,
                acp_session_new_latency_ms: None,
                acp_prompt_duration_ms: None,
                acp_pre_prompt_metadata_latency_ms: None,
                acp_pre_prompt_metadata_timeout: false,
                acp_pre_prompt_metadata_digest_bytes: 0,
                legacy_broad_discovery_snapshot: None,
                runtime_receipt: None,
                runtime_tool_path_preflight_json: None,
            })
        }
    }

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let target_path = tmp.path().join("review/prepush.json");
    std::fs::create_dir_all(target_path.parent().unwrap()).unwrap();

    let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![
        Arc::new(P057FailedFixtureAdapter) as Arc<dyn acp::adapters::AcpAdapter>,
    ]));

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
            workflow_id: "wf-p057-degraded-import".into(),
            workflow_title: "P057 Degraded Import Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: chrono::Utc::now(),
            current_state: Some("state_review".into()),
            chainworks_meta_root: Some(
                tmp.path()
                    .join(".chainworks")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "review_stage".into();
    stage.label = "Review Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
            Some("review_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "review_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "fixture-agent",
                "provider": "failed_fixture",
                "session_reuse_scope": serde_json::Value::Null,
                "stage_degraded_output_policy": {
                    "mode": "allow_valid_contract_outputs",
                    "contracts": ["prepush_review_v1"],
                    "failure_kinds": ["provider_quota"],
                    "max_settlement": "valid_outputs_from_failed_execution"
                },
                "declared_outputs": [{
                    "output_name": "prepush_review_report",
                    "target_path": target_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "prepush_review_v1",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": "prepush_review_report",
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": ["status"]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let canonical = artifact_contracts::canonical_contract_field(
        &pool,
        run_id,
        "prepush_review_report",
        "status",
    )
    .await
    .unwrap();
    assert_eq!(canonical, Some(serde_json::json!("pass")));

    let projection = artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("P057 degraded run-state projection");
    let contract = &projection.active_index_json["contracts"]["prepush_review_v1"];
    assert_eq!(contract["status"], "pass");
    assert_eq!(
        contract["output_settlement"],
        AgentOutputSettlement::ValidOutputsFromFailedExecution.to_string()
    );
    assert_eq!(contract["partial"], true);
    assert_eq!(
        contract["source_stage_execution_id"],
        stage_exec_id.to_string()
    );

    let agent_exec = agent_executions::find_by_stage(&pool, stage_exec_id)
        .await
        .unwrap()
        .pop()
        .expect("agent execution");
    let runtime_facts =
        db::repos::agent_execution_runtime_facts::find_by_execution_id(&pool, agent_exec.id)
            .await
            .unwrap()
            .expect("runtime facts");
    assert_eq!(
        runtime_facts.failure_kind,
        Some(AgentFailureKind::ProviderQuota)
    );
    assert_eq!(
        runtime_facts.output_settlement,
        AgentOutputSettlement::ValidOutputsFromFailedExecution
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_imports_implementation_self_assessment_summary() {
    use std::os::unix::fs::PermissionsExt;

    use acp::adapters::claude::ClaudeAgentAdapter;
    use acp::AcpRuntimeManager;
    use domain::artifact_contracts::ImplementationSelfAssessmentStatus;
    use domain::run::Run;
    use engine::executor::BackgroundExecutor;
    use engine::orchestrator::Orchestrator;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let target_path = tmp
        .path()
        .join("implementation")
        .join("self-assessment.json");

    let script = tmp.path().join("acp_self_assessment_fixture.py");
    std::fs::write(&script, r#"#!/usr/bin/env python3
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
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":"self-assessment-session"}})

msg = recv()
payload = {
    "implementation_complete": True,
    "verification_green": False,
    "remaining_code_tasks": [],
    "handoff_tasks": [],
    "known_risks": ["CloudKit manual smoke evidence remains outside code-owned verification."],
    "tests_run": ["cargo test was blocked by missing toolchain"],
    "docs_impacted": []
}
send({
    "jsonrpc":"2.0",
    "method":"session/update",
    "params":{"update":{"sessionUpdate":"agent_message_chunk","message":{"content":[{
        "type":"text",
        "text":"<<<CHAINWORKS_OUTPUT:implementation_self_assessment>>>" + json.dumps(payload) + "<<<END_CHAINWORKS_OUTPUT>>>"
    }]}}}
})
send({"jsonrpc":"2.0","id":msg["id"],"result":{"stopReason":"end_turn","sessionId":"self-assessment-session"}})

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

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(
        &pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-self-assessment".into(),
            workflow_title: "Self Assessment Workflow".into(),
            workspace_root: workspace_root.clone(),
            artifact_root: workspace_root.clone(),
            started_at: Utc::now(),
            ..crate::test_records::run()
        },
    )
    .await
    .unwrap();

    let mut stage = make_stage(stage_exec_id, run_id, StageStatus::Running);
    stage.stage_id = "implementation_stage".into();
    stage.label = "Implementation Stage".into();
    stages::insert(&pool, &stage).await.unwrap();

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
            Some("implementation_stage".into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": "implementation_stage",
                "stage_execution_id": stage_exec_id.to_string(),
                "agent_id": "code_writer",
                "provider": "claude",
                "legacy_broad_discovery_policy": "workflow_opt_in",
                "session_reuse_scope": "same_agent_family_within_run",
                "session_family_id": "self-assessment",
                "declared_outputs": [{
                    "output_name": "implementation_self_assessment",
                    "target_path": target_path.to_string_lossy(),
                    "schema": {
                        "contract_id": "implementation_self_assessment_v2",
                        "format": "json",
                        "human_format": serde_json::Value::Null,
                        "machine_format": "json",
                        "validation_mode": "strict_structured",
                        "normalized_artifact_name": serde_json::Value::Null,
                        "raw_artifact_name": serde_json::Value::Null,
                        "required_fields": [
                            "implementation_complete",
                            "verification_green",
                            "remaining_code_tasks",
                            "handoff_tasks",
                            "known_risks",
                            "tests_run",
                            "docs_impacted"
                        ]
                    },
                    "companion_output_name": serde_json::Value::Null,
                    "companion_path": serde_json::Value::Null
                }]
            }),
        )
        .await
        .unwrap();

    assert!(executor.process_next_item().await.unwrap());

    let summary =
        artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id)
            .await
            .unwrap()
            .expect("implementation self-assessment summary should be imported");
    assert_eq!(
        summary.summary.status,
        ImplementationSelfAssessmentStatus::Blocked
    );
    assert_eq!(summary.summary.implementation_complete, Some(true));
    assert_eq!(summary.summary.verification_green, Some(false));
    assert_eq!(summary.summary.blocking_remaining_code_task_count, Some(0));
}

#[tokio::test]
async fn malformed_implementation_self_assessment_import_persists_invalid_active_summary() {
    use acp::AcpRuntimeManager;
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        ImplementationSelfAssessmentStatus, IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;
    use engine::executor::BackgroundExecutor;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    std::fs::create_dir_all(&implementation_dir).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    runs::insert(&pool, &run).await.unwrap();

    let artifact_path = artifact_root.join(IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH);
    std::fs::write(&artifact_path, br#"{ "implementation_complete": true, "#).unwrap();
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: artifact_path.to_string_lossy().into_owned(),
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
        .persist_implementation_self_assessment_summary_if_applicable(&artifact)
        .await
        .unwrap();

    let summary =
        artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id)
            .await
            .unwrap()
            .expect("malformed v2 generation should remain active as invalid truth");
    assert_eq!(
        summary.summary.status,
        ImplementationSelfAssessmentStatus::Invalid
    );
    assert_eq!(summary.source_kind, "v2");
    assert!(summary.summary.raw_artifact_available);
    assert!(summary
        .summary
        .validation_errors
        .iter()
        .any(|issue| issue.code == "malformed_json"));
}

#[tokio::test]
async fn blocked_implementation_assessment_routes_back_to_refinement() {
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        ImplementationSelfAssessmentStatus, IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    std::fs::create_dir_all(&implementation_dir).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    let frozen_plan = workflow::compiler::compile(
        run.workflow_yaml_path.as_deref().unwrap(),
        run.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    run.workflow_snapshot_json = Some(
        frozen_plan
            .workflow_snapshot_json
            .replace(
                r#""when":"implementation_review_summary.status == vars.implementation_review_target_status""#,
                r#""when":"implementation_review_summary.status == vars.implementation_review_target_status or implementation_review_summary.status == 'release_evidence_blocked'""#,
            )
            .replace(
                r#""when":"implementation_review_summary.status != vars.implementation_review_target_status""#,
                r#""when":"implementation_review_summary.status != vars.implementation_review_target_status and implementation_review_summary.status != 'release_evidence_blocked'""#,
            ),
    );
    run.catalog_snapshot_json = Some(frozen_plan.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let self_assessment_path = implementation_dir.join("self-assessment.json");
    let raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": false,
        "remaining_code_tasks": [],
        "handoff_tasks": [{
            "summary": "Capture manual smoke evidence",
            "owner_class": "manual_evidence",
            "target_stage": "state_9_implementation_reviewed",
            "blocking_review": true,
            "evidence": "verification is blocked until the operator captures smoke evidence"
        }],
        "known_risks": ["Rust toolchain missing in verification environment"],
        "tests_run": ["cargo test: blocked"],
        "docs_impacted": []
    });
    std::fs::write(
        &self_assessment_path,
        serde_json::to_vec_pretty(&raw).unwrap(),
    )
    .unwrap();
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: self_assessment_path.to_string_lossy().into_owned(),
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
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &summary,
        artifact.created_at,
    )
    .await
    .unwrap();
    let active =
        artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id)
            .await
            .unwrap()
            .expect("active self-assessment summary");
    assert_eq!(
        active.summary.status,
        ImplementationSelfAssessmentStatus::Blocked
    );

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let review_artifact = artifacts::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|artifact| artifact.name == "implementation_review_summary")
        .expect("blocked verification should synthesize implementation review summary");
    let review: serde_json::Value =
        serde_json::from_slice(&std::fs::read(review_artifact.file_path).unwrap()).unwrap();
    assert_eq!(
        review["status"],
        serde_json::json!("release_evidence_blocked")
    );
    assert_eq!(
        review["implementation_self_assessment_summary"]["status"],
        serde_json::json!("blocked")
    );
    assert_eq!(
        review["handoff_tasks"][0]["summary"],
        serde_json::json!("Capture manual smoke evidence")
    );
    assert_eq!(
        review["implementation_self_assessment_summary"]["handoff_tasks"][0]["owner_class"],
        serde_json::json!("manual_evidence")
    );

    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated.current_state.as_deref(),
        Some("state_10_implementation_refined")
    );
    assert_eq!(updated.status, RunStatus::Running);

    let release_stage = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|stage| stage.stage_id == "state_11_manual_release");
    assert!(
        release_stage.is_none(),
        "release evidence blockers must not create a manual release gate"
    );

    let release_approvals = approvals::list_by_run(&pool, run_id).await.unwrap();
    assert!(
        !release_approvals.iter().any(|approval| {
            approval.stage_id == "state_11_manual_release"
                && approval.decision == ApprovalDecision::Requested
        }),
        "release evidence blockers must not request operator release approval"
    );

    let queued_invocations = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|item| {
            item.kind == db::work_item::WorkItemKind::InvokeAgent
                && item.stage_id.as_deref() == Some("state_9_implementation_reviewed")
        })
        .count();
    assert_eq!(queued_invocations, 0);
}
