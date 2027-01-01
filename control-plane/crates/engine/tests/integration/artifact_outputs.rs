#[cfg(unix)]
fn envelope_fixture_runtime(dir: &std::path::Path, script_name: &str, session_id: &str, output_name: &str,) -> Arc<acp::AcpRuntimeManager> {
    let body = format!(
        r#"msg = recv()
if msg is None: sys.exit(1)
reply(msg, {{"protocolVersion": 1}})

msg = recv()
if msg is None: sys.exit(1)
session_id = "{session_id}"
reply(msg, {{"sessionId": session_id}})

msg = recv()
if msg is None: sys.exit(1)
send({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","message":{{"content":[{{"type":"text","text":"<<<CHAINWORKS_OUTPUT:{output_name}>>>{{\"summary\":\"ok\"}}<<<END_CHAINWORKS_OUTPUT>>>"}}]}}}}}}}})
finish_prompt(msg, session_id)

try:
    recv()
except Exception:
    pass

sys.exit(0)
"#
    );
    acp_session::runtime(&dir.join(script_name), &body)
}

const PREPUSH_REPORT: ApiOutput<'static> = ("prepush_review_report", "prepush_review_v1", &["status"]);
const SELF_ASSESSMENT: ApiOutput<'static> = ("implementation_self_assessment", "implementation_self_assessment_v2",
    &["implementation_complete", "verification_green", "remaining_code_tasks", "handoff_tasks", "known_risks", "tests_run", "docs_impacted"]);

/// Answers one turn with a single named output, the way a provider reply is parsed.
struct ReplyAdapter { status: AgentStatus, transcript: &'static str, output: (&'static str, &'static [u8]), }

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for ReplyAdapter {
    fn provider_name(&self) -> &str { "claude" }

    async fn open_session(&self, _req: &acp::ExecutionRequest,) -> anyhow::Result<acp::session::AcpSessionHandle> {
        anyhow::bail!("reply fixture does not provide reusable sessions") }

    async fn execute(&self, req: acp::ExecutionRequest) -> anyhow::Result<acp::ExecutionResult> {
        Ok(acp::ExecutionResult {
            discovered_artifacts: vec![acp::DiscoveredArtifact { name: self.output.0.into(),
                content: self.output.1.to_vec(), source_path: None, source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            }],
            transcript_text: Some(self.transcript.into()), session_generation_id: req.session_generation_id,
            ..acp::ExecutionResult::new(AgentExecutionId::new(), self.status.clone()) })
    }
}

fn reply_runtime(status: AgentStatus, transcript: &'static str, output: (&'static str, &'static [u8]),) -> Arc<acp::AcpRuntimeManager> {
    Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(ReplyAdapter { status, transcript, output }) as Arc<dyn acp::adapters::AcpAdapter>]))
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_indexes_declared_record_output() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap(); let workspace_root = tmp.path().to_string_lossy().into_owned();
    let acp = envelope_fixture_runtime(tmp.path(), "acp_record_output_fixture.py", "record-output-session", "proposal_review_summary",);
    let (run_id, stage_exec_id, _) = seed_api_invocation(&pool, &workspace_root, ("review_stage", "fixture-agent"),
        Some(("proposal_review_summary", "fixture_summary_v1", &["summary"])), serde_json::json!({"session_reuse_scope": null}),).await;
    let (_work_queue, executor) = executor_and_queue(&pool, acp);
    assert!(process_due_item(&executor).await.unwrap());
    let persisted = artifacts::list_by_run(&pool, run_id).await.unwrap();
    let artifact = persisted.iter().find(|a| a.contract_id == "fixture_summary_v1").expect("declared output should persist");
    assert_eq!(artifact.name, "proposal_review_summary");
    assert_eq!(artifact.file_path, format!("chainworks://runs/{run_id}/workflow-outputs/1/proposal_review_summary"));
    assert_eq!(accepted_record(&pool, run_id, "proposal_review_summary").await, Some(serde_json::json!({"summary": "ok"})));
    let execution = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap().pop().unwrap();
    assert_eq!(execution.status, AgentStatus::Completed); assert_eq!(artifact.agent_execution_id, Some(execution.id.to_string()));
    assert!(std::fs::read_dir(tmp.path()).unwrap().all(|entry| !entry.unwrap().file_name().to_string_lossy().contains("proposal_review_summary")),
        "a workflow result must not appear in the workspace");

    // No reaper, next stage or terminal checkpoint runs in this harness.
    // The accepted record must already have its own, matching operator entry.
    let entries = projections::list_artifacts_projection(&pool, &run_id.to_string()).await.unwrap();
    let entry = entries.iter().find(|entry| entry.id == artifact.id.to_string()).expect("accepted record missing from the operator list");
    assert_eq!((&entry.stage_id, &entry.name, &entry.file_path, entry.format.as_str(), entry.is_pinned, &entry.report_kind, &entry.checksum_sha256),
        (&artifact.stage_id, &artifact.name, &artifact.file_path, artifact.format.to_string().as_str(), artifact.is_pinned, &artifact.report_kind, &artifact.checksum_sha256));
}

#[tokio::test]
async fn proposal_057_invoke_agent_imports_declared_contract_output_into_active_index() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap();
    let acp = reply_runtime(AgentStatus::Completed, "review finished", ("prepush_review_report", br#"{"status":"pass"}"#),);
    let (run_id, stage_exec_id, _) = seed_api_invocation(&pool, &tmp.path().to_string_lossy(), ("review_stage", "fixture-agent"), Some(PREPUSH_REPORT),
        serde_json::json!({"session_reuse_scope": "same_agent_family_within_run", "session_family_id": "fixture-agent"}),).await;
    let (_work_queue, executor) = executor_and_queue(&pool, acp);
    assert!(process_due_item(&executor).await.unwrap());
    let canonical = artifact_contracts::canonical_contract_field(&pool, run_id, "prepush_review_report", "status").await.unwrap();
    assert_eq!(canonical, Some(serde_json::json!("pass")));
    let projection = artifact_contracts::find_run_state_projection(&pool, run_id).await.unwrap().expect("P057 run-state projection");
    assert_eq!(projection.active_index_json["contracts"]["prepush_review_v1"]["status"], "pass");
    assert_eq!(projection.active_index_json["contracts"]["prepush_review_v1"]["source_stage_execution_id"],
        stage_exec_id.to_string());
}

#[tokio::test]
async fn proposal_057_failed_provider_result_settles_valid_outputs_by_degraded_policy() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap();
    let acp = reply_runtime(AgentStatus::Failed,
        "provider quota limit reached after producing valid structured output", ("prepush_review_report", br#"{"status":"pass"}"#),);
    let (run_id, stage_exec_id, _) = seed_api_invocation(&pool, &tmp.path().to_string_lossy(), ("review_stage", "fixture-agent"), Some(PREPUSH_REPORT),
        serde_json::json!({ "session_reuse_scope": null,
            "stage_degraded_output_policy": { "mode": "allow_valid_contract_outputs",
                "contracts": ["prepush_review_v1"], "failure_kinds": ["provider_quota"],
                "max_settlement": "valid_outputs_from_failed_execution" }}),).await;
    let (_work_queue, executor) = executor_and_queue(&pool, acp);
    assert!(process_due_item(&executor).await.unwrap());
    let agent_exec = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap().pop().expect("agent execution");
    let runtime_facts = agent_execution_runtime_facts::find_by_execution_id(&pool, agent_exec.id).await.unwrap().expect("runtime facts");
    assert_eq!(runtime_facts.failure_kind, Some(AgentFailureKind::ProviderQuota));
    assert_eq!(runtime_facts.output_settlement, AgentOutputSettlement::ValidOutputsFromFailedExecution);
    assert_eq!(artifact_contracts::canonical_contract_field(&pool, run_id, "prepush_review_report", "status").await.unwrap(),
        Some(serde_json::json!("pass")));
    let projection = artifact_contracts::find_run_state_projection(&pool, run_id).await.unwrap().expect("P057 degraded run-state projection");
    let contract = &projection.active_index_json["contracts"]["prepush_review_v1"];
    assert_eq!(contract["status"], "pass"); assert_eq!(contract["output_settlement"], AgentOutputSettlement::ValidOutputsFromFailedExecution.to_string());
    assert_eq!(contract["partial"], true); assert_eq!(contract["source_stage_execution_id"], stage_exec_id.to_string());
}

#[cfg(unix)]
#[tokio::test]
async fn test_invoke_agent_imports_implementation_self_assessment_summary() {
    use domain::artifact_contracts::ImplementationSelfAssessmentStatus;
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap(); let workspace_root = tmp.path().to_string_lossy().into_owned();
    let script = tmp.path().join("acp_self_assessment_fixture.py");
    let acp = acp_session::runtime(&script,
        r#"msg = recv_strict()
reply(msg, {"protocolVersion": 1})

msg = recv_strict()
send({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":"self-assessment-session"}})

msg = recv_strict()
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
    recv_strict()
except Exception:
    pass
sys.exit(0)
"#,
    );
    let (run_id, _, _) = seed_api_invocation(&pool, &workspace_root, ("implementation_stage", "code_writer"), Some(SELF_ASSESSMENT),
        serde_json::json!({"session_reuse_scope": "same_agent_family_within_run", "session_family_id": "self-assessment"}),).await;
    let (_work_queue, executor) = executor_and_queue(&pool, acp);
    assert!(process_due_item(&executor).await.unwrap());
    let summary = artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id).await.unwrap()
            .expect("implementation self-assessment summary should be imported");
    assert_eq!(summary.summary.status,
        ImplementationSelfAssessmentStatus::Blocked);
    assert_eq!(summary.summary.implementation_complete, Some(true)); assert_eq!(summary.summary.verification_green, Some(false));
    assert_eq!(summary.summary.blocking_remaining_code_task_count, Some(0));
}

/// A required output that is absent or malformed ends the attempt with typed evidence. Nothing asks
/// the provider again, and a file with the declared name does not stand in for the answer.
#[cfg(unix)]
#[tokio::test]
async fn missing_output_settles_without_a_second_prompt_or_a_repair_record() {
    use domain::validation::{ValidationFailureClass, ValidationFailureRecord, ValidationStatus};
    for (case, answer, settlement, failure_class) in [
        ("missing", "The report is finished.", AgentOutputSettlement::MissingRequiredOutputs, ValidationFailureClass::NoOutputProduced),
        ("malformed", "<<<CHAINWORKS_OUTPUT:prepush_review_report>>>{\"status\": \"pass\", <<<END_CHAINWORKS_OUTPUT>>>",
            AgentOutputSettlement::InvalidRequiredOutputs, ValidationFailureClass::OutputContractMismatch),
    ] {
        let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap(); let root = tmp.path().canonicalize().unwrap();
        let prompts = root.join("prompts.log");
        // The provider stays ready to answer, so a repair prompt would be counted too.
        let acp = acp_session::runtime(&root.join("acp_output_failure_fixture.py"), &format!(r#"initialize()
open_session("output-failure-session")
while True:
    msg = recv()
    if msg is None: sys.exit(0)
    if msg.get("method") == "session/prompt":
        with open({prompts}, "a") as log: log.write("prompt\n")
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"update": {{"sessionUpdate": "agent_message_chunk",
            "message": {{"content": [{{"type": "text", "text": {answer}}}]}}}}}}}})
        finish_prompt(msg, "output-failure-session")
    elif "id" in msg:
        reply(msg, {{}})
"#, prompts = serde_json::json!(prompts), answer = serde_json::json!(answer)));
        let (run_id, stage_exec_id, item_id) = seed_api_invocation(&pool, &root.to_string_lossy(), ("review_stage", "fixture-agent"), Some(PREPUSH_REPORT),
            serde_json::json!({}),).await;
        let run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
        let declared = std::path::Path::new(run.chainworks_meta_root.as_deref().unwrap()).join("prepush_review_report.json");
        std::fs::create_dir_all(declared.parent().unwrap()).unwrap();
        for path in [declared, root.join("prepush_review_report"), root.join("prepush_review_report.json")] { std::fs::write(path, r#"{"status":"pass"}"#).unwrap(); }
        let (_work_queue, executor) = executor_and_queue(&pool, acp);
        let error = process_due_item(&executor).await.unwrap_err();
        assert!(error.to_string().contains("do not prove the same run owner with valid required outputs"), "{case}: {error:#}");
        assert_eq!(std::fs::read_to_string(&prompts).unwrap(), "prompt\n", "{case}: the provider gets exactly one prompt");
        let executions = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap();
        assert_eq!(executions.len(), 1, "{case}");
        let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, executions[0].id).await.unwrap().expect("runtime facts");
        assert_eq!((executions[0].status.clone(), facts.output_settlement, facts.valid_required_outputs), (AgentStatus::Failed, settlement, false), "{case}");
        let evidence: ValidationFailureRecord = serde_json::from_str(
            stored_stage(&pool, stage_exec_id).await.validation_failure_json.as_deref().expect("typed validation evidence")).unwrap();
        assert_eq!((evidence.agent_execution_id, evidence.failure_class), (executions[0].id, failure_class), "{case}");
        let output = evidence.output_results.iter().find(|result| result.output_name == "prepush_review_report").expect("result of the declared output");
        assert_eq!((output.contract_id.as_deref(), &output.status), (Some("prepush_review_v1"), &ValidationStatus::Failed), "{case}");
        assert_eq!(accepted_record(&pool, run_id, "prepush_review_report").await, None, "{case}: nothing is accepted");
        assert_eq!(db::repos::workflow_outputs::current_generation(&pool, run_id).await.unwrap(), 0, "{case}");
        for count in ["SELECT COUNT(*) FROM output_contract_repair_events WHERE run_id = $1", "SELECT COUNT(*) FROM output_contract_repair_leases WHERE run_id = $1",
            "SELECT COUNT(*) FROM active_artifact_contracts WHERE run_id = $1"] {
            let rows: i64 = sqlx::query_scalar(count).bind(run_id.to_string()).fetch_one(&pool).await.unwrap();
            assert_eq!(rows, 0, "{case}: {count}");
        }
        let items = work_items::list_by_run(&pool, run_id).await.unwrap();
        assert_eq!(items.iter().filter(|i| i.kind == WorkItemKind::InvokeAgent).map(|i| (i.id.as_str(), i.status.clone())).collect::<Vec<_>>(), [(item_id.as_str(), WorkItemStatus::Failed)],
            "{case}: no other invocation is queued");
    }
}

#[tokio::test]
async fn malformed_implementation_self_assessment_reply_is_not_accepted() {
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap();
    let acp = reply_runtime(AgentStatus::Completed, "assessment finished",
        ("implementation_self_assessment", br#"{ "implementation_complete": true, "#),);
    let (run_id, stage_exec_id, _) = seed_api_invocation(&pool, &tmp.path().to_string_lossy(), ("implementation_stage", "code_writer"), Some(SELF_ASSESSMENT),
        serde_json::json!({"session_reuse_scope": null}),).await;
    let (_work_queue, executor) = executor_and_queue(&pool, acp);
    let error = process_due_item(&executor).await.unwrap_err();
    assert!(error.to_string().contains("do not prove the same run owner with valid required outputs"), "{error:#}");
    let execution = agent_executions::find_by_stage(&pool, stage_exec_id).await.unwrap().pop().unwrap();
    let facts = agent_execution_runtime_facts::find_by_execution_id(&pool, execution.id).await.unwrap().expect("runtime facts");
    assert_eq!((execution.status, facts.output_settlement, facts.valid_required_outputs), (AgentStatus::Failed, AgentOutputSettlement::InvalidRequiredOutputs, false));
    assert!(artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id).await.unwrap().is_none(),
        "a malformed reply must not become the active assessment");
    assert_eq!(db::repos::workflow_outputs::current_generation(&pool, run_id).await.unwrap(), 0);
}

#[tokio::test]
async fn blocked_implementation_assessment_routes_back_to_refinement() {
    use domain::artifact_contracts::{ ImplementationSelfAssessmentStatus, IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    let pool = test_pool().await; let tmp = tempfile::tempdir().unwrap(); let artifact_root = tmp.path().join(".chainworks"); let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = tmp.path().to_string_lossy().into_owned();
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_9_implementation_reviewed".into());
    freeze_review_transitions(&mut run,
        "implementation_review_summary.status == vars.implementation_review_target_status or implementation_review_summary.status == 'release_evidence_blocked'",
        "implementation_review_summary.status != vars.implementation_review_target_status and implementation_review_summary.status != 'release_evidence_blocked'",
    );
    runs::insert(&pool, &run).await.unwrap();
    let raw = serde_json::json!({ "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true, "verification_green": false, "remaining_code_tasks": [],
        "handoff_tasks": [{ "summary": "Capture manual smoke evidence",
            "owner_class": "manual_evidence", "target_stage": "state_9_implementation_reviewed", "blocking_review": true,
            "evidence": "verification is blocked until the operator captures smoke evidence"
        }],
        "known_risks": ["Rust toolchain missing in verification environment"], "tests_run": ["cargo test: blocked"],
        "docs_impacted": []
    });
    let mut writer_stage = make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
    writer_stage.stage_id = "state_8_implementation_continued".into();
    stages::insert(&pool, &writer_stage).await.unwrap();
    accept_contract_record(&pool, run_id, writer_stage.id, ("implementation_self_assessment", IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID), &raw.to_string()).await;
    let active = artifact_contracts::find_active_implementation_self_assessment_summary(&pool, run_id).await.unwrap().expect("active self-assessment summary");
    assert_eq!(active.summary.status, ImplementationSelfAssessmentStatus::Blocked);
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let review = accepted_record(&pool, run_id, "implementation_review_summary").await.expect("blocked verification should synthesize implementation review summary");
    assert_eq!(review["status"], serde_json::json!("release_evidence_blocked"));
    assert_eq!(review["implementation_self_assessment_summary"]["status"], serde_json::json!("blocked"));
    assert_eq!(review["handoff_tasks"][0]["summary"], serde_json::json!("Capture manual smoke evidence"));
    assert_eq!(review["implementation_self_assessment_summary"]["handoff_tasks"][0]["owner_class"],
        serde_json::json!("manual_evidence"));
    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(updated.current_state.as_deref(), Some("state_10_implementation_refined")); assert_eq!(updated.status, RunStatus::Running);
    assert!(stages::list_by_run(&pool, run_id).await.unwrap().iter().all(|s| s.stage_id != "state_11_manual_release"),
        "release evidence blockers must not create a manual release gate");
    assert!(
        !approvals::list_by_run(&pool, run_id).await.unwrap().iter()
            .any(|a| a.stage_id == "state_11_manual_release" && a.decision == ApprovalDecision::Requested),
        "release evidence blockers must not request operator release approval");
    let queued_invocations = work_items::list_by_run(&pool, run_id).await.unwrap().into_iter()
        .filter(|i| i.kind == WorkItemKind::InvokeAgent && i.stage_id.as_deref() == Some("state_9_implementation_reviewed")).count();
    assert_eq!(queued_invocations, 0);
}
