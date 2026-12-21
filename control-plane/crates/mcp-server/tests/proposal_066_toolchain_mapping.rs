/// P066 Phase 0 MCP surface tests.
///
/// Covers:
/// - NULL actual_toolchain_mapping_diagnostics_json → legacy_row_unavailable sentinel
/// - Stored disabled_by_policy JSON → correct MCP key exposure
/// - policy_source is always runplan_snapshot or synthesized_legacy (never agent_catalog)
/// - Absolute paths are not exposed in MCP reports
use chrono::Utc;
use db::repos::{agent_executions, ideas, runs, stages};
use domain::agent::{AgentExecution, AgentStatus};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::work_queue::WorkQueue;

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

fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Running,
        workflow_id: "wf-p066-mcp".into(),
        workflow_title: "P066 MCP Test".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        completed_at: None,
        cancellation_requested_at: None,
        cancellation_settled_at: None,
        cancellation_settlement_log: None,
        current_state: Some("state_1".into()),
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
    }
}

fn make_command_handler(pool: sqlx::PgPool) -> CommandHandler {
    let events = event_bus::new_bus(16);
    CommandHandler::new(pool.clone(), events, WorkQueue::new(pool))
}

async fn seed_execution_with_diagnostics(
    pool: &sqlx::PgPool,
    diagnostics_json: Option<&str>,
) -> (RunId, StageExecutionId, AgentExecutionId) {
    fixtures::seed_execution(
        pool,
        diagnostics_json,
        "wf-p066-mcp",
        "P066 MCP Test",
        "P066 MCP test idea",
    )
    .await
}

fn make_command_handler(pool: sqlx::PgPool) -> CommandHandler {
    let events = event_bus::new_bus(16);
    CommandHandler::new(pool.clone(), events, WorkQueue::new(pool))
}

fn mcp_execution_truth_report(payload: &serde_json::Value) -> &serde_json::Value {
    payload["reports"]
        .as_array()
        .expect("payload must have reports array")
        .iter()
        .find(|item| item["report_kind"] == "mcp_execution_truth")
        .expect("mcp_execution_truth report must be present")
}

/// P066: NULL diagnostics column → legacy_row_unavailable sentinel synthesized in MCP.
/// Matches normative example mcp_legacy from proposal §normative_examples.
#[tokio::test]
async fn p066_mcp_null_toolchain_diagnostics_synthesizes_legacy_row_unavailable() {
    let pool = test_pool().await;
    let (run_id, _, _) = seed_execution_with_diagnostics(&pool, None).await;

    let payload = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &make_command_handler(pool.clone()),
        &auth::Principal::new("operator", auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();

    let canonical = mcp_execution_truth_report(&payload);
    let exec = &canonical["agent_executions"][0];
    let diag = &exec["actual_toolchain_mapping_diagnostics"];

    assert_eq!(
        diag["mapping_state"], "legacy_row_unavailable",
        "NULL column must synthesize legacy_row_unavailable"
    );
    assert_eq!(diag["mapping_enabled"], false);
    assert_eq!(diag["inactive_reason"], "legacy_row");
    assert_eq!(diag["policy_source"], "synthesized_legacy");
    assert!(diag["policy_version"].is_null());
    assert_eq!(diag["version"], 1);
}

/// P066: Stored disabled_by_policy JSON → correct MCP key exposure.
/// policy_source must be runplan_snapshot (never agent_catalog).
#[tokio::test]
async fn p066_mcp_disabled_by_policy_diagnostics_exposed_correctly() {
    let diagnostics_json = serde_json::json!({
        "version": 1,
        "mapping_state": "disabled_by_policy",
        "mapping_enabled": false,
        "inactive_reason": "policy_disabled",
        "policy_source": "runplan_snapshot",
        "policy_version": 1,
        "provider_family": "claude"
    })
    .to_string();

    let pool = test_pool().await;
    let (run_id, _, _) = seed_execution_with_diagnostics(&pool, Some(&diagnostics_json)).await;

    let payload = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &make_command_handler(pool.clone()),
        &auth::Principal::new("operator", auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();

    let canonical = mcp_execution_truth_report(&payload);
    let exec = &canonical["agent_executions"][0];
    let diag = &exec["actual_toolchain_mapping_diagnostics"];

    assert_eq!(diag["mapping_state"], "disabled_by_policy");
    assert_eq!(diag["mapping_enabled"], false);
    assert_eq!(diag["inactive_reason"], "policy_disabled");
    assert_eq!(
        diag["policy_source"], "runplan_snapshot",
        "policy_source must be runplan_snapshot for compiled executions"
    );
    assert_ne!(
        diag["policy_source"], "agent_catalog",
        "agent_catalog must never be an authoritative policy_source per DEC-003"
    );
    assert_eq!(diag["policy_version"], 1);
    assert_eq!(diag["provider_family"], "claude");
    assert_eq!(diag["version"], 1);
}

/// P066: Absolute filesystem paths must not appear in MCP reports.
#[tokio::test]
async fn p066_mcp_absolute_paths_not_exposed_in_reports() {
    let diagnostics_json = serde_json::json!({
        "version": 1,
        "mapping_state": "active",
        "mapping_enabled": true,
        "inactive_reason": null,
        "policy_source": "runplan_snapshot",
        "policy_version": 1,
        "provider_family": "xcode",
        "absolute_derived_data_path": "/Users/testuser/toolchain_home/providers/xcode/run-xyz/xcode/DerivedData"
    })
    .to_string();

    let pool = test_pool().await;
    let (run_id, _, _) = seed_execution_with_diagnostics(&pool, Some(&diagnostics_json)).await;

    let payload = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &make_command_handler(pool.clone()),
        &auth::Principal::new("operator", auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();

    let canonical = mcp_execution_truth_report(&payload);
    let diag = &canonical["agent_executions"][0]["actual_toolchain_mapping_diagnostics"];
    let diag_str = diag.to_string();

    assert!(
        !diag_str.contains("/Users/testuser"),
        "absolute paths must not appear in MCP diagnostics payload"
    );
    assert_eq!(diag["mapping_state"], "active");
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
