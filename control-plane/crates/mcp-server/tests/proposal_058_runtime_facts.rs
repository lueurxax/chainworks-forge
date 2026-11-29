use std::sync::Arc;

use chrono::Utc;
use db::pool::create_pool;
use db::repos::{
    agent_execution_discovery_diagnostics, agent_execution_runtime_facts,
    agent_retry_budget_ledger, escalation, ideas, runs,
};
use domain::agent::{AgentExecutionRuntimeFacts, AgentFailureKind, AgentOutputSettlement};
use domain::discovery::AgentExecutionDiscoveryDiagnostics;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::work_queue::WorkQueue;
use mcp_server::protocol::JsonRpcRequest;
use mcp_server::server::McpServer;

#[path = "../../../test-support/northbound/runtime_facts.rs"]
mod fixtures;
use fixtures::{
    accepted_discovery_decision, discovery_payload, stale_discovery_decision, test_pool,
};

async fn seed_execution(pool: &sqlx::SqlitePool) -> (RunId, StageExecutionId, AgentExecutionId) {
    let (run, stage, agent, _) = fixtures::seed_execution(pool, "fresh", None, false).await;
    (run, stage, agent)
}

async fn setup_pool() -> sqlx::SqlitePool {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    let writer = Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .unwrap();
    pool
}

fn make_command_handler(pool: sqlx::SqlitePool) -> CommandHandler {
    let events = event_bus::new_bus(32);
    CommandHandler::new(pool.clone(), events.clone(), WorkQueue::new(pool))
}

#[tokio::test]
async fn proposal_058_reports_get_includes_runtime_facts_with_snake_case_fields() {
    let pool = test_pool().await;

    let (run_id, stage_execution_id, agent_execution_id) = seed_execution(&pool).await;
    sqlx::query("UPDATE agent_executions SET session_reuse_disposition = ?1 WHERE id = ?2")
        .bind("fresh_after_transport_error")
        .bind(agent_execution_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let ledger = agent_retry_budget_ledger::upsert_quota_failure(
        &pool,
        run_id,
        stage_execution_id,
        agent_execution_id,
        Some(Utc::now() + chrono::Duration::minutes(30)),
    )
    .await
    .unwrap();
    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.failure_kind = Some(AgentFailureKind::ProviderQuota);
    facts.failure_kind_raw_debug = Some("future_provider_quota_variant".into());
    facts.failure_message_redacted = Some("limit resets 10pm (Asia/Nicosia)".into());
    facts.retry_after = Some(now);
    facts.operator_action_hint = Some(domain::agent::OperatorActionHint::WaitUntilRetryAfter);
    facts.output_settlement = AgentOutputSettlement::MissingRequiredOutputs;
    facts.valid_required_outputs = false;
    facts.late_output_count = 2;
    facts.ignored_late_output_count = 1;
    facts.session_reuse_reason = Some("same_family_within_run".into());
    facts.quota_ledger_id = Some(ledger.id.clone());
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let payload = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &make_command_handler(pool.clone()),
        &auth::Principal::new("operator", auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();

    let canonical = payload["reports"]
        .as_array()
        .expect("reports array")
        .iter()
        .find(|item| item["report_kind"] == serde_json::json!("mcp_execution_truth"))
        .expect("mcp execution truth report");
    let execution = &canonical["agent_executions"][0];
    let runtime_facts = &execution["runtime_facts"];

    assert_eq!(
        execution["agent_execution_id"],
        agent_execution_id.to_string()
    );
    assert_eq!(
        execution["backend_profile_id"],
        serde_json::json!("codex_with_mcp")
    );
    assert_eq!(
        runtime_facts["agent_execution_id"],
        agent_execution_id.to_string()
    );
    assert_eq!(runtime_facts["failure_kind"], "provider_quota");
    assert_eq!(
        runtime_facts["failure_kind_raw_debug"],
        "future_provider_quota_variant"
    );
    assert_eq!(runtime_facts["failure_kind_version"], 1);
    assert_eq!(
        runtime_facts["failure_message_redacted"],
        "limit resets 10pm (Asia/Nicosia)"
    );
    assert_eq!(runtime_facts["retry_after"], now.to_rfc3339());
    assert_eq!(
        runtime_facts["operator_action_hint"],
        "wait_until_retry_after"
    );
    assert_eq!(
        runtime_facts["output_settlement"],
        "missing_required_outputs"
    );
    assert_eq!(runtime_facts["valid_required_outputs"], false);
    assert_eq!(runtime_facts["late_output_count"], 2);
    assert_eq!(runtime_facts["ignored_late_output_count"], 1);
    assert_eq!(
        runtime_facts["session_reuse_reason"],
        "same_family_within_run"
    );
    assert_eq!(
        runtime_facts["fresh_provider_process"],
        serde_json::json!(true)
    );
    assert_eq!(runtime_facts["provider_session_id"], "provider-session-1");
    assert_eq!(
        runtime_facts["active_session_generation_id"],
        "session-generation-1"
    );
    assert_eq!(runtime_facts["active_generation_matches_execution"], true);
    assert_eq!(runtime_facts["generation_status"], "active");
    assert_eq!(runtime_facts["quota_ledger_id"], ledger.id);
    assert!(runtime_facts["created_at"].is_string());
    assert!(runtime_facts["updated_at"].is_string());

    // SEC-REPORTS-AUTHZ-001: Observer must be denied reports.get entirely.
    // failure_kind_raw_debug and other operator-grade fields are inaccessible
    // because non-operators are rejected at the authorization gate.
    let observer_err = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &make_command_handler(pool.clone()),
        &auth::Principal::new("observer", auth::PrincipalClass::Observer),
    )
    .await
    .expect_err("Observer must be denied reports.get (SEC-REPORTS-AUTHZ-001)");
    assert!(
        observer_err.to_string().contains("requires Operator"),
        "denial message must identify Operator requirement; got: {observer_err}"
    );

    let server = McpServer::new(
        pool.clone(),
        Arc::new(make_command_handler(pool.clone())),
        auth::PrincipalTable::test_fixture(),
    );
    // HIGH-001: report:// exposes execution evidence; Operator-only.
    let resource_response = server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(serde_json::json!(1)),
                method: "resources/read".into(),
                params: Some(serde_json::json!({
                    "uri": format!("report://{}", run_id),
                })),
            },
            &auth::Principal::new("operator", auth::PrincipalClass::Operator),
        )
        .await;
    // HIGH-001: report:// is Operator-only; Observer must be denied.
    let observer_server = McpServer::new(
        pool.clone(),
        Arc::new(make_command_handler(pool.clone())),
        auth::PrincipalTable::test_fixture(),
    );
    let observer_resource_response = observer_server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(serde_json::json!(99)),
                method: "resources/read".into(),
                params: Some(serde_json::json!({ "uri": format!("report://{}", run_id) })),
            },
            &auth::Principal::new("obs-denial", auth::PrincipalClass::Observer),
        )
        .await;
    assert!(
        observer_resource_response.error.is_some(),
        "Observer must NOT be able to read report:// (HIGH-001 regression)"
    );

    assert!(
        resource_response.error.is_none(),
        "Operator resource read error: {:?}",
        resource_response.error
    );
    let resource_text = resource_response.result.as_ref().unwrap()["contents"][0]["text"]
        .as_str()
        .expect("resource text");
    let resource_payload: serde_json::Value = serde_json::from_str(resource_text).unwrap();
    let resource_runtime_facts = &resource_payload["agent_executions"][0]["runtime_facts"];
    assert_eq!(
        resource_runtime_facts["agent_execution_id"],
        agent_execution_id.to_string()
    );
    assert_eq!(resource_runtime_facts["failure_kind"], "provider_quota");
    // Operator sees the unredacted raw_debug value.
    assert_eq!(
        resource_runtime_facts["failure_kind_raw_debug"],
        "future_provider_quota_variant"
    );
    assert_eq!(
        resource_runtime_facts["failure_message_redacted"],
        "limit resets 10pm (Asia/Nicosia)"
    );
    assert_eq!(
        resource_runtime_facts["session_generation_id"],
        "session-generation-1"
    );
    assert_eq!(
        resource_runtime_facts["fresh_provider_process"],
        serde_json::json!(true)
    );
    assert_eq!(resource_runtime_facts["quota_ledger_id"], ledger.id);
}

#[tokio::test]
async fn proposal_053_reports_get_projects_discovery_reconciliation_pending() {
    let pool = test_pool().await;

    let (run_id, _stage_execution_id, agent_execution_id) = seed_execution(&pool).await;
    let now = Utc::now();
    let diagnostics = AgentExecutionDiscoveryDiagnostics::from_payload(
        discovery_payload(
            agent_execution_id,
            vec![
                accepted_discovery_decision(agent_execution_id),
                stale_discovery_decision(agent_execution_id),
            ],
            now,
        ),
        now,
    );
    agent_execution_discovery_diagnostics::upsert(&pool, &diagnostics)
        .await
        .unwrap();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    let payload = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &make_command_handler(pool.clone()),
        &auth::Principal::new("operator", auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();

    let canonical = payload["reports"]
        .as_array()
        .expect("reports array")
        .iter()
        .find(|item| item["report_kind"] == serde_json::json!("mcp_execution_truth"))
        .expect("mcp execution truth report");
    let execution = &canonical["agent_executions"][0];
    assert_eq!(
        execution["discovery_diagnostics"]["reconciliation_pending"],
        true
    );
    assert_eq!(
        execution["discovery_diagnostics"]["stale_output_count"],
        serde_json::json!(1)
    );
    assert_eq!(
        execution["discovery_diagnostics"]["missing_required_output_count"],
        serde_json::json!(1)
    );
    assert_eq!(
        execution["discovery_diagnostics"]["payload"]["resume_warnings"],
        serde_json::json!(["reconciliation_pending"])
    );
    assert_eq!(
        execution["discovery_diagnostics"]["runtime_facts_present"],
        true
    );
    assert_eq!(
        execution["discovery_diagnostics"]["matching_active_artifact_generation_count"],
        0
    );
    assert_eq!(
        execution["runtime_facts"]["output_settlement"],
        "valid_outputs_from_completed_execution"
    );
    assert_eq!(execution["runtime_facts"]["valid_required_outputs"], false);
}

// ── SEC-004: non-Operator MCP readback authz contract ─────────────────────────

/// SEC-004: build_escalation_readback_summary_json must NOT include dominant_pause_reason_raw.
/// Agent/Observer principals see only paused_chain_count and has_active_escalation.
#[tokio::test]
async fn p058_sec004_non_operator_summary_excludes_dominant_pause_reason() {
    use domain::escalation::EscalationLedger;
    use domain::ids::RunId;
    use mcp_server::tools::runs::build_escalation_readback_summary_json;

    let pool = setup_pool().await;
    let run_id = RunId::new();
    let idea_id = domain::ids::IdeaId::new();
    ideas::insert(
        &pool,
        &domain::idea::Idea {
            id: idea_id,
            title: "sec004 test".into(),
            body: "authz".into(),
            workspace_root_path: None,
            project_key: None,
            status: domain::idea::IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await
    .unwrap();
    runs::insert(
        &pool,
        &domain::run::Run {
            id: run_id,
            idea_id,
            status: domain::run::RunStatus::Running,
            workflow_id: "wf".into(),
            workflow_title: "Workflow".into(),
            workspace_root: "/tmp".into(),
            artifact_root: "/tmp".into(),
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: None,
            workflow_yaml_path: None,
            agent_catalog_yaml_path: None,
            worktree_root: None,
            base_branch: None,
            base_revision: None,
            target_branch: None,
            delivery_configuration_json: None,
            delivery_preflight_json: None,
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: None,
            catalog_snapshot_hash: None,
            workflow_snapshot_json: None,
            catalog_snapshot_json: None,
            drift_detected_at: None,
            drift_details_json: None,
            chainworks_meta_root: None,
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let now = Utc::now();
    // Insert a paused ledger so there IS a pause reason that could be leaked.
    let ledger = EscalationLedger {
        id: "ledger-sec004-authz".into(),
        run_id,
        stage_id: "state_3".into(),
        stage_execution_id: None,
        agent_id: "code_writer".into(),
        policy_id: "policy-sec004".into(),
        policy_hash: "sha256:s4authz".into(),
        status_raw: "paused".into(),
        current_tier_id: None,
        current_tier_kind_raw: None,
        chain_attempt_index: 1,
        trigger_raw: Some("contract_output_failure".into()),
        pause_reason_raw: Some("escalation_chain_exhausted".into()),
        operator_action_hint: None,
        runbook_anchor: None,
        created_at: now,
        updated_at: now,
    };
    escalation::insert_ledger(&pool, &ledger).await.unwrap();

    let summary = build_escalation_readback_summary_json(&pool, run_id)
        .await
        .unwrap();

    assert!(
        summary.get("dominant_pause_reason_raw").is_none(),
        "non-Operator summary must not expose dominant_pause_reason_raw (SEC-004); got: {summary:?}"
    );
    assert_eq!(
        summary.get("paused_chain_count").and_then(|v| v.as_i64()),
        Some(1),
        "paused_chain_count must reflect the paused ledger"
    );
    assert_eq!(
        summary
            .get("has_active_escalation")
            .and_then(|v| v.as_bool()),
        Some(true),
    );
    assert_eq!(
        summary.get("chains_redacted").and_then(|v| v.as_bool()),
        Some(true),
    );
}

// ── SEC HIGH-001: run:// resource must not leak snapshot fields to non-Operator ─────────────────

/// SEC HIGH-001: Agent principals must not recover catalog_snapshot_json (which contains frozen
/// escalation policies) or other operator-only fields via the run:// resource surface.
/// Operator readback must be unaffected.
#[tokio::test]
async fn p058_sec001_run_resource_agent_cannot_see_snapshot_fields() {
    let pool = setup_pool().await;
    let idea_id = domain::ids::IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(
        &pool,
        &domain::idea::Idea {
            id: idea_id,
            title: "sec001 run-resource test".into(),
            body: "escalation policy leak prevention".into(),
            workspace_root_path: None,
            project_key: None,
            status: domain::idea::IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await
    .unwrap();

    runs::insert(
        &pool,
        &domain::run::Run {
            id: run_id,
            idea_id,
            status: domain::run::RunStatus::Running,
            workflow_id: "wf-snap".into(),
            workflow_title: "Snapshot Run".into(),
            workspace_root: "/tmp/ws".into(),
            artifact_root: "/tmp/art".into(),
            started_at: Utc::now(),
            completed_at: None,
            cancellation_requested_at: None,
            cancellation_settled_at: None,
            cancellation_settlement_log: None,
            current_state: Some("state_1".into()),
            workflow_yaml_path: Some("/workspace/workflows/main.yaml".into()),
            agent_catalog_yaml_path: Some("/workspace/agents/agents.yaml".into()),
            worktree_root: Some("/tmp/worktrees/cw-test".into()),
            base_branch: Some("main".into()),
            base_revision: None,
            target_branch: Some("cw/feature".into()),
            delivery_configuration_json: Some(r#"{"repo_identifier":"repo-snap"}"#.into()),
            delivery_preflight_json: Some(r#"{"passed":true}"#.into()),
            workflow_family: None,
            project_key: None,
            risk_class: None,
            stack: None,
            workflow_snapshot_hash: Some("sha256:wf-snap".into()),
            catalog_snapshot_hash: Some("sha256:cat-snap".into()),
            workflow_snapshot_json: Some(r#"{"states":{"state_1":{}}}"#.into()),
            catalog_snapshot_json: Some(
                r#"{"escalation_policies":[{"policy_id":"p_secret"}]}"#.into(),
            ),
            drift_detected_at: None,
            drift_details_json: Some(r#"{"policy_hash_mismatch":true}"#.into()),
            chainworks_meta_root: Some("/Users/user/Documents/Chainworks Forge/.chainworks".into()),
            review_routing_json: None,
            closeout_readiness_mode: None,
        },
    )
    .await
    .unwrap();

    let server = McpServer::new(
        pool.clone(),
        Arc::new(make_command_handler(pool.clone())),
        auth::PrincipalTable::test_fixture(),
    );

    let operator_only_fields = [
        "catalog_snapshot_json",
        "workflow_snapshot_json",
        "delivery_configuration_json",
        "delivery_preflight_json",
        "drift_details_json",
        "chainworks_meta_root",
        "workflow_yaml_path",
        "agent_catalog_yaml_path",
        "worktree_root",
    ];

    // Agent principal must not receive any operator-only snapshot fields via run://.
    let agent_response = server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(serde_json::json!(1)),
                method: "resources/read".into(),
                params: Some(serde_json::json!({ "uri": format!("run://{}", run_id) })),
            },
            &auth::Principal::new("agent-sec001", auth::PrincipalClass::Agent),
        )
        .await;
    assert!(
        agent_response.error.is_none(),
        "run:// resource read error for agent: {:?}",
        agent_response.error
    );
    let agent_text = agent_response.result.as_ref().unwrap()["contents"][0]["text"]
        .as_str()
        .expect("agent resource text");
    let agent_run: serde_json::Value = serde_json::from_str(agent_text).unwrap();
    for field in &operator_only_fields {
        assert!(
            agent_run.get(*field).is_none(),
            "Agent must not receive {field} via run:// (SEC HIGH-001); got: {agent_run:?}"
        );
    }

    // Observer principal must also be redacted.
    let observer_response = server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(serde_json::json!(2)),
                method: "resources/read".into(),
                params: Some(serde_json::json!({ "uri": format!("run://{}", run_id) })),
            },
            &auth::Principal::new("obs-sec001", auth::PrincipalClass::Observer),
        )
        .await;
    let observer_text = observer_response.result.as_ref().unwrap()["contents"][0]["text"]
        .as_str()
        .expect("observer resource text");
    let observer_run: serde_json::Value = serde_json::from_str(observer_text).unwrap();
    for field in &operator_only_fields {
        assert!(
            observer_run.get(*field).is_none(),
            "Observer must not receive {field} via run:// (SEC HIGH-001)"
        );
    }

    // Operator principal must still receive the full run including snapshot fields.
    let operator_response = server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(serde_json::json!(3)),
                method: "resources/read".into(),
                params: Some(serde_json::json!({ "uri": format!("run://{}", run_id) })),
            },
            &auth::Principal::new("op-sec001", auth::PrincipalClass::Operator),
        )
        .await;
    let operator_text = operator_response.result.as_ref().unwrap()["contents"][0]["text"]
        .as_str()
        .expect("operator resource text");
    let operator_run: serde_json::Value = serde_json::from_str(operator_text).unwrap();
    assert!(
        operator_run.get("catalog_snapshot_json").is_some(),
        "Operator must receive catalog_snapshot_json via run:// (SEC HIGH-001)"
    );
    assert!(
        operator_run.get("workflow_snapshot_json").is_some(),
        "Operator must receive workflow_snapshot_json via run://"
    );
    assert!(
        operator_run.get("chainworks_meta_root").is_some(),
        "Operator must receive chainworks_meta_root via run://"
    );
}

// ── SEC-P079-MCP-001: runtime_receipt p079 path fields must not reach non-operators ───────────

/// SEC-P079-MCP-001: non-operator callers must not see p079_normalized_path,
/// p079_matched_canonical_path, or permission payload fields in runtime_receipt.
/// Operators must still see the full receipt.
#[tokio::test]
async fn p079_sec_mcp001_runtime_receipt_sanitized_for_non_operator() {
    use db::repos::agent_execution_runtime_facts;
    use db::repos::agent_execution_runtime_receipts;
    use domain::agent::{AgentExecutionRuntimeFacts, AgentExecutionRuntimeReceiptRecord};

    let pool = test_pool().await;
    let (run_id, _stage_execution_id, agent_execution_id) = seed_execution(&pool).await;

    // Insert runtime facts so runtime_facts_json is produced.
    let now = Utc::now();
    let facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    // Insert a runtime receipt that contains P079 path fields in permission_roundtrips.
    let receipt_json = serde_json::json!({
        "schema_version": 1,
        "transport_family": "acp",
        "provider": "claude",
        "provider_session_id": "prov-session-secret",
        "session_generation_id": "gen-1",
        "status": "completed",
        "started_at": "2026-01-01T00:00:00Z",
        "xcode_shim_injected": false,
        "requires_xcode_host_execution": false,
        "handshake": {},
        "counters": {
            "total_messages": 10,
            "session_update_count": 2,
            "permission_request_count": 1,
            "permission_grant_sent_count": 1,
            "permission_grant_failed_count": 0,
            "agent_message_chunk_count": 5,
            "agent_thought_chunk_count": 0,
            "tool_call_count": 1,
            "tool_call_update_count": 0,
            "plan_update_count": 0,
            "meaningful_progress_count": 3,
            "unknown_notification_count": 0
        },
        "permission_roundtrips": [{
            "request_id": "req-1",
            "requested_at_ms": 100,
            "request_summary": "Write to /Users/test/artifacts/output.json",
            "request_payload": r#"{"tool":"write_file","path":"/Users/test/artifacts/output.json"}"#,
            "grant_sent_at_ms": 110,
            "grant_summary": "Granted write to /Users/test/artifacts",
            "grant_payload": r#"{"granted":true,"path":"/Users/test/artifacts/output.json"}"#,
            "first_post_grant_event_at_ms": 120,
            "first_post_grant_event_kind": "tool_result",
            "first_post_grant_event_detail": "wrote /Users/test/artifacts/output.json",
            "outcome": "post_grant_activity_observed",
            "p079_tool_name": "write_file",
            "p079_normalized_path": "/Users/test/artifacts/output.json",
            "p079_matched_canonical_path": "/Users/test/artifacts/output.json",
            "p079_decision_reason": "canonical_path_allowed: /Users/test/artifacts/output.json",
            "p079_resource_kind": "file"
        }],
        "first_events": [{"at_ms": 50, "kind": "initialize", "detail": "/Users/test/artifacts"}],
        "last_events": [{"at_ms": 200, "kind": "completed", "detail": "done /Users/test/artifacts/output.json"}],
        "p079_unsafe_continuation": false
    })
    .to_string();

    agent_execution_runtime_receipts::upsert(
        &pool,
        &AgentExecutionRuntimeReceiptRecord {
            agent_execution_id,
            provider: "claude".into(),
            transport_family: "acp".into(),
            status: "completed".into(),
            failure_phase: None,
            event_count: 10,
            last_event_kind: Some("completed".into()),
            last_event_at_ms: Some(200),
            receipt_json,
            created_at: now,
            updated_at: now,
        },
    )
    .await
    .unwrap();

    // Operator sees full receipt including p079 path fields.
    let operator_payload = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &make_command_handler(pool.clone()),
        &auth::Principal::new("operator", auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();
    let operator_exec = operator_payload
        .get("reports")
        .and_then(|reports| reports.as_array())
        .unwrap()
        .iter()
        .find(|item| item["report_kind"] == "mcp_execution_truth")
        .unwrap();
    let op_receipt = &operator_exec["agent_executions"][0]["runtime_facts"]["runtime_receipt"];
    let op_roundtrip = &op_receipt["permission_roundtrips"][0];
    assert_eq!(
        op_roundtrip["p079_normalized_path"], "/Users/test/artifacts/output.json",
        "Operator must see p079_normalized_path in runtime_receipt"
    );
    assert_eq!(
        op_roundtrip["p079_matched_canonical_path"], "/Users/test/artifacts/output.json",
        "Operator must see p079_matched_canonical_path in runtime_receipt"
    );
    assert_eq!(
        op_receipt["provider_session_id"], "prov-session-secret",
        "Operator must see provider_session_id in runtime_receipt"
    );

    // SEC-REPORTS-AUTHZ-001: Observer/Agent must be denied reports.get entirely.
    // The p079 runtime_receipt path fields are operator-grade data; non-operators
    // are blocked at the authorization gate before any report data is read.
    for (principal_id, class) in [
        ("observer", auth::PrincipalClass::Observer),
        ("agent-sec-p079-mcp001", auth::PrincipalClass::Agent),
    ] {
        let err = mcp_server::tools::reports::execute(
            "reports.get",
            serde_json::json!({ "run_id": run_id.to_string() }),
            &pool,
            &make_command_handler(pool.clone()),
            &auth::Principal::new(principal_id, class),
        )
        .await
        .expect_err("non-Operator reports.get must be denied (SEC-REPORTS-AUTHZ-001)");
        assert!(
            err.to_string().contains("requires Operator"),
            "denial message must identify Operator requirement; got: {err}"
        );
    }
}

// ── SEC-P079-MCP-001: invocation_owner_key must be gated on operator-debug ───────────────────────

/// SEC-P079-MCP-001 regression: Observer/Agent callers of reports.get must NOT see
/// runtime_facts.invocation_owner_key, which is a stable cross-report correlation value
/// encoding run/stage/task/session lineage. Operator callers retain the field.
#[tokio::test]
async fn p079_sec_mcp_001_non_operator_reports_get_hides_invocation_owner_key() {
    let pool = setup_pool().await;

    // seed_execution sets invocation_owner_key = Some("owner-key")
    let (run_id, _stage_execution_id, agent_execution_id) = seed_execution(&pool).await;
    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    // SEC-REPORTS-AUTHZ-001: Observer/Agent must be denied reports.get entirely.
    // invocation_owner_key (and all other operator-grade fields) are inaccessible
    // because non-operators are rejected at the authorization gate.
    for (principal_id, class) in [
        ("observer-sec-p079", auth::PrincipalClass::Observer),
        ("agent-sec-p079", auth::PrincipalClass::Agent),
    ] {
        let err = mcp_server::tools::reports::execute(
            "reports.get",
            serde_json::json!({ "run_id": run_id.to_string() }),
            &pool,
            &make_command_handler(pool.clone()),
            &auth::Principal::new(principal_id, class),
        )
        .await
        .expect_err("non-Operator reports.get must be denied (SEC-REPORTS-AUTHZ-001)");
        assert!(
            err.to_string().contains("requires Operator"),
            "denial message must identify Operator requirement; got: {err}"
        );
    }

    // Operator MUST see invocation_owner_key.
    let operator_payload = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &make_command_handler(pool.clone()),
        &auth::Principal::new("operator-sec-p079", auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();
    let operator_canonical = operator_payload
        .get("reports")
        .and_then(|reports| reports.as_array())
        .unwrap()
        .iter()
        .find(|item| item["report_kind"] == serde_json::json!("mcp_execution_truth"))
        .expect("operator mcp execution truth report");
    let operator_runtime_facts = &operator_canonical["agent_executions"][0]["runtime_facts"];
    assert_eq!(
        operator_runtime_facts["invocation_owner_key"],
        serde_json::json!("owner-key"),
        "Operator must still see invocation_owner_key (SEC-P079-MCP-001 regression)"
    );
}
