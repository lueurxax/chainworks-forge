#[path = "../../domain/test-support/records.rs"]
mod test_records;

use std::sync::Arc;

use auth::{Principal, PrincipalClass};
use chrono::Utc;
use db::repos::{
    agent_execution_discovery_diagnostics, agent_execution_runtime_facts,
    agent_execution_runtime_receipts, agent_retry_budget_ledger, escalation, ideas, runs,
};
use domain::agent::{
    AgentExecutionRuntimeFacts, AgentExecutionRuntimeReceiptRecord, AgentFailureKind,
    AgentOutputSettlement,
};
use domain::discovery::AgentExecutionDiscoveryDiagnostics;
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::work_queue::WorkQueue;
use mcp_server::protocol::{JsonRpcRequest, JsonRpcResponse};
use mcp_server::server::McpServer;
use serde_json::{json, Value};

#[path = "../../../test-support/northbound/runtime_facts.rs"]
mod fixtures;
use fixtures::{accepted_discovery_decision, discovery_payload, stale_discovery_decision};

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(
        &pool,
        std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())),
    )
    .await
    .unwrap();
    pool
}

async fn seed_execution(pool: &sqlx::PgPool) -> (RunId, StageExecutionId, AgentExecutionId) {
    let (run, stage, agent, _) = fixtures::seed_execution(pool, "fresh", None, false).await;
    (run, stage, agent)
}

async fn setup_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

fn make_command_handler(pool: sqlx::PgPool) -> CommandHandler {
    CommandHandler::new(pool.clone(), event_bus::new_bus(32), WorkQueue::new(pool))
}

fn make_server(pool: &sqlx::PgPool) -> McpServer {
    McpServer::new(
        pool.clone(),
        Arc::new(make_command_handler(pool.clone())),
        auth::PrincipalTable::test_fixture(),
    )
}

async fn exec_reports_get(
    pool: &sqlx::PgPool,
    run_id: RunId,
    principal_id: &str,
    class: PrincipalClass,
) -> Result<Value, String> {
    mcp_server::tools::reports::execute(
        "reports.get",
        json!({ "run_id": run_id.to_string() }),
        pool,
        &make_command_handler(pool.clone()),
        &Principal::new(principal_id, class),
    )
    .await
    .map_err(|e| e.to_string())
}

fn execution_truth_report(payload: &Value) -> &Value {
    payload["reports"]
        .as_array()
        .expect("reports array")
        .iter()
        .find(|item| item["report_kind"] == "mcp_execution_truth")
        .expect("mcp execution truth report")
}

async fn assert_reports_get_denied(
    pool: &sqlx::PgPool,
    run_id: RunId,
    principal_id: &str,
    class: PrincipalClass,
) {
    let err = exec_reports_get(pool, run_id, principal_id, class)
        .await
        .expect_err("non-Operator reports.get must be denied (SEC-REPORTS-AUTHZ-001)");
    assert!(
        err.to_string().contains("requires Operator"),
        "denial message must identify Operator requirement; got: {err}"
    );
}

async fn read_resource_raw(
    server: &McpServer,
    id: i64,
    uri: &str,
    principal_id: &str,
    class: PrincipalClass,
) -> JsonRpcResponse {
    server
        .handle_request(
            JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(id)),
                method: "resources/read".into(),
                params: Some(json!({ "uri": uri })),
            },
            &Principal::new(principal_id, class),
        )
        .await
}

async fn read_resource_json(
    server: &McpServer,
    id: i64,
    uri: &str,
    principal_id: &str,
    class: PrincipalClass,
) -> Value {
    let resp = read_resource_raw(server, id, uri, principal_id, class).await;
    assert!(resp.error.is_none(), "resource read error: {:?}", resp.error);
    let text = resp.result.as_ref().unwrap()["contents"][0]["text"]
        .as_str()
        .expect("resource text");
    serde_json::from_str(text).unwrap()
}

async fn insert_idea(pool: &sqlx::PgPool, title: &str, body: &str) -> IdeaId {
    let idea_id = IdeaId::new();
    ideas::insert(
        pool,
        &domain::idea::Idea {
            id: idea_id,
            title: title.into(),
            body: body.into(),
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    idea_id
}

#[tokio::test]
async fn proposal_058_reports_get_includes_runtime_facts_with_snake_case_fields() {
    let pool = test_pool().await;
    let (run_id, stage_execution_id, agent_execution_id) = seed_execution(&pool).await;
    sqlx::query("UPDATE agent_executions SET session_reuse_disposition = $1 WHERE id = $2")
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

    let payload = exec_reports_get(&pool, run_id, "operator", PrincipalClass::Operator)
        .await
        .unwrap();
    let execution = &execution_truth_report(&payload)["agent_executions"][0];
    let rf = &execution["runtime_facts"];
    let exec_id_str = agent_execution_id.to_string();

    assert_eq!(execution["agent_execution_id"], exec_id_str);
    assert_eq!(execution["backend_profile_id"], json!("codex_with_mcp"));
    assert_eq!(rf["agent_execution_id"], exec_id_str);
    assert_eq!(rf["failure_kind"], "provider_quota");
    assert_eq!(
        rf["failure_kind_raw_debug"],
        "future_provider_quota_variant"
    );
    assert_eq!(rf["failure_kind_version"], 1);
    assert_eq!(
        rf["failure_message_redacted"],
        "limit resets 10pm (Asia/Nicosia)"
    );
    assert_eq!(rf["retry_after"], now.to_rfc3339());
    assert_eq!(rf["operator_action_hint"], "wait_until_retry_after");
    assert_eq!(rf["output_settlement"], "missing_required_outputs");
    assert_eq!(rf["valid_required_outputs"], false);
    assert_eq!(rf["late_output_count"], 2);
    assert_eq!(rf["ignored_late_output_count"], 1);
    assert_eq!(rf["session_reuse_reason"], "same_family_within_run");
    assert_eq!(rf["fresh_provider_process"], json!(true));
    assert_eq!(rf["provider_session_id"], "provider-session-1");
    assert_eq!(rf["active_session_generation_id"], "session-generation-1");
    assert_eq!(rf["active_generation_matches_execution"], true);
    assert_eq!(rf["generation_status"], "active");
    assert_eq!(rf["quota_ledger_id"], ledger.id);
    assert!(rf["created_at"].is_string());
    assert!(rf["updated_at"].is_string());

    // SEC-REPORTS-AUTHZ-001: Observer must be denied reports.get entirely.
    assert_reports_get_denied(&pool, run_id, "observer", PrincipalClass::Observer).await;

    let report_uri = format!("report://{run_id}");
    // HIGH-001: report:// is Operator-only; Observer must be denied.
    let observer_resp = read_resource_raw(
        &make_server(&pool),
        99,
        &report_uri,
        "obs-denial",
        PrincipalClass::Observer,
    )
    .await;
    assert!(
        observer_resp.error.is_some(),
        "Observer must NOT be able to read report:// (HIGH-001 regression)"
    );

    let resource_payload = read_resource_json(
        &make_server(&pool),
        1,
        &report_uri,
        "operator",
        PrincipalClass::Operator,
    )
    .await;
    let rrf = &resource_payload["agent_executions"][0]["runtime_facts"];
    assert_eq!(rrf["agent_execution_id"], exec_id_str);
    assert_eq!(rrf["failure_kind"], "provider_quota");
    assert_eq!(
        rrf["failure_kind_raw_debug"],
        "future_provider_quota_variant"
    );
    assert_eq!(
        rrf["failure_message_redacted"],
        "limit resets 10pm (Asia/Nicosia)"
    );
    assert_eq!(rrf["session_generation_id"], "session-generation-1");
    assert_eq!(rrf["fresh_provider_process"], json!(true));
    assert_eq!(rrf["quota_ledger_id"], ledger.id);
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

    let payload = exec_reports_get(&pool, run_id, "operator", PrincipalClass::Operator)
        .await
        .unwrap();
    let execution = &execution_truth_report(&payload)["agent_executions"][0];
    let diag = &execution["discovery_diagnostics"];
    assert_eq!(diag["reconciliation_pending"], true);
    assert_eq!(diag["stale_output_count"], json!(1));
    assert_eq!(diag["missing_required_output_count"], json!(1));
    assert_eq!(
        diag["payload"]["resume_warnings"],
        json!(["reconciliation_pending"])
    );
    assert_eq!(diag["runtime_facts_present"], true);
    assert_eq!(diag["matching_active_artifact_generation_count"], 0);
    assert_eq!(
        execution["runtime_facts"]["output_settlement"],
        "valid_outputs_from_completed_execution"
    );
    assert_eq!(execution["runtime_facts"]["valid_required_outputs"], false);
}

/// SEC-004: build_escalation_readback_summary_json must NOT include dominant_pause_reason_raw.
#[tokio::test]
async fn p058_sec004_non_operator_summary_excludes_dominant_pause_reason() {
    use domain::escalation::EscalationLedger;
    use mcp_server::tools::runs::build_escalation_readback_summary_json;

    let pool = setup_pool().await;
    let run_id = RunId::new();
    let idea_id = insert_idea(&pool, "sec004 test", "authz").await;
    runs::insert(
        &pool,
        &domain::run::Run {
            id: run_id,
            workspace_root: "/tmp".into(),
            artifact_root: "/tmp".into(),
            ..crate::test_records::test_run(idea_id)
        },
    )
    .await
    .unwrap();

    let now = Utc::now();
    escalation::insert_ledger(
        &pool,
        &EscalationLedger {
            id: "ledger-sec004-authz".into(),
            stage_id: "state_3".into(),
            agent_id: "code_writer".into(),
            policy_id: "policy-sec004".into(),
            policy_hash: "sha256:s4authz".into(),
            status_raw: "paused".into(),
            chain_attempt_index: 1,
            trigger_raw: Some("contract_output_failure".into()),
            pause_reason_raw: Some("escalation_chain_exhausted".into()),
            created_at: now,
            updated_at: now,
            ..crate::test_records::test_escalation_ledger(run_id)
        },
    )
    .await
    .unwrap();

    let summary = build_escalation_readback_summary_json(&pool, run_id)
        .await
        .unwrap();
    assert!(
        summary.get("dominant_pause_reason_raw").is_none(),
        "non-Operator summary must not expose dominant_pause_reason_raw (SEC-004); got: {summary:?}"
    );
    assert_eq!(summary["paused_chain_count"].as_i64(), Some(1));
    assert_eq!(summary["has_active_escalation"].as_bool(), Some(true));
    assert_eq!(summary["chains_redacted"].as_bool(), Some(true));
}

/// SEC HIGH-001: Agent/Observer must not recover operator-only snapshot fields via run://.
#[tokio::test]
async fn p058_sec001_run_resource_agent_cannot_see_snapshot_fields() {
    let pool = setup_pool().await;
    let idea_id = insert_idea(
        &pool,
        "sec001 run-resource test",
        "escalation policy leak prevention",
    )
    .await;
    let run_id = RunId::new();
    runs::insert(
        &pool,
        &domain::run::Run {
            id: run_id,
            workflow_id: "wf-snap".into(),
            workflow_title: "Snapshot Run".into(),
            artifact_root: "/tmp/art".into(),
            current_state: Some("state_1".into()),
            workflow_yaml_path: Some("/workspace/workflows/main.yaml".into()),
            agent_catalog_yaml_path: Some("/workspace/agents/agents.yaml".into()),
            worktree_root: Some("/tmp/worktrees/cw-test".into()),
            base_branch: Some("main".into()),
            target_branch: Some("cw/feature".into()),
            delivery_configuration_json: Some(r#"{"repo_identifier":"repo-snap"}"#.into()),
            delivery_preflight_json: Some(r#"{"passed":true}"#.into()),
            workflow_snapshot_hash: Some("sha256:wf-snap".into()),
            catalog_snapshot_hash: Some("sha256:cat-snap".into()),
            workflow_snapshot_json: Some(r#"{"states":{"state_1":{}}}"#.into()),
            catalog_snapshot_json: Some(
                r#"{"escalation_policies":[{"policy_id":"p_secret"}]}"#.into(),
            ),
            drift_details_json: Some(r#"{"policy_hash_mismatch":true}"#.into()),
            chainworks_meta_root: Some("/Users/user/Documents/Chainworks Forge/.chainworks".into()),
            ..crate::test_records::test_run(idea_id)
        },
    )
    .await
    .unwrap();

    let server = make_server(&pool);
    let uri = format!("run://{run_id}");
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

    for (id, principal_id, class) in [
        (1, "agent-sec001", PrincipalClass::Agent),
        (2, "obs-sec001", PrincipalClass::Observer),
    ] {
        let run_json = read_resource_json(&server, id, &uri, principal_id, class.clone()).await;
        for field in &operator_only_fields {
            assert!(
                run_json.get(*field).is_none(),
                "{class:?} must not receive {field} via run:// (SEC HIGH-001); got: {run_json:?}"
            );
        }
    }

    let operator_run =
        read_resource_json(&server, 3, &uri, "op-sec001", PrincipalClass::Operator).await;
    for field in [
        "catalog_snapshot_json",
        "workflow_snapshot_json",
        "chainworks_meta_root",
    ] {
        assert!(
            operator_run.get(field).is_some(),
            "Operator must receive {field} via run:// (SEC HIGH-001)"
        );
    }
}

/// SEC-P079-MCP-001: non-operator callers must not see p079 path fields in runtime_receipt.
#[tokio::test]
async fn p079_sec_mcp001_runtime_receipt_sanitized_for_non_operator() {
    let pool = test_pool().await;
    let (run_id, _stage_execution_id, agent_execution_id) = seed_execution(&pool).await;
    let now = Utc::now();
    agent_execution_runtime_facts::upsert(
        &pool,
        &AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now),
    )
    .await
    .unwrap();

    let receipt_json = json!({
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
            "total_messages": 10, "session_update_count": 2, "permission_request_count": 1,
            "permission_grant_sent_count": 1, "permission_grant_failed_count": 0,
            "agent_message_chunk_count": 5, "agent_thought_chunk_count": 0,
            "tool_call_count": 1, "tool_call_update_count": 0, "plan_update_count": 0,
            "meaningful_progress_count": 3, "unknown_notification_count": 0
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

    let operator_payload = exec_reports_get(&pool, run_id, "operator", PrincipalClass::Operator)
        .await
        .unwrap();
    let op_receipt = &execution_truth_report(&operator_payload)["agent_executions"][0]
        ["runtime_facts"]["runtime_receipt"];
    let op_roundtrip = &op_receipt["permission_roundtrips"][0];
    assert_eq!(
        op_roundtrip["p079_normalized_path"],
        "/Users/test/artifacts/output.json"
    );
    assert_eq!(
        op_roundtrip["p079_matched_canonical_path"],
        "/Users/test/artifacts/output.json"
    );
    assert_eq!(op_receipt["provider_session_id"], "prov-session-secret");

    for (principal_id, class) in [
        ("observer", PrincipalClass::Observer),
        ("agent-sec-p079-mcp001", PrincipalClass::Agent),
    ] {
        assert_reports_get_denied(&pool, run_id, principal_id, class).await;
    }
}

/// SEC-P079-MCP-001 regression: non-operator reports.get denied; Operator sees invocation_owner_key.
#[tokio::test]
async fn p079_sec_mcp_001_non_operator_reports_get_hides_invocation_owner_key() {
    let pool = setup_pool().await;
    let (run_id, _stage_execution_id, agent_execution_id) = seed_execution(&pool).await;
    let now = Utc::now();
    let mut facts = AgentExecutionRuntimeFacts::defaults_for(agent_execution_id, now);
    facts.output_settlement = AgentOutputSettlement::ValidOutputsFromCompletedExecution;
    facts.valid_required_outputs = true;
    agent_execution_runtime_facts::upsert(&pool, &facts)
        .await
        .unwrap();

    for (principal_id, class) in [
        ("observer-sec-p079", PrincipalClass::Observer),
        ("agent-sec-p079", PrincipalClass::Agent),
    ] {
        assert_reports_get_denied(&pool, run_id, principal_id, class).await;
    }

    let operator_payload =
        exec_reports_get(&pool, run_id, "operator-sec-p079", PrincipalClass::Operator)
            .await
            .unwrap();
    assert_eq!(
        execution_truth_report(&operator_payload)["agent_executions"][0]["runtime_facts"]
            ["invocation_owner_key"],
        json!("owner-key"),
        "Operator must still see invocation_owner_key (SEC-P079-MCP-001 regression)"
    );
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
