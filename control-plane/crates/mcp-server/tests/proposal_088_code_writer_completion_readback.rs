use std::sync::Arc;

use db::pool::create_pool;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::work_queue::WorkQueue;
use mcp_server::tools::{reports, runs as mcp_runs};

#[path = "../../../test-support/northbound/completion.rs"]
mod fixtures;

async fn seed_receipt(
    pool: &sqlx::SqlitePool,
) -> (RunId, StageExecutionId, AgentExecutionId, String) {
    fixtures::seed_receipt(
        pool,
        "p088-mcp-receipt-readback",
        "extraction_input_truncated",
        0,
    )
    .await
}

fn make_command_handler(pool: sqlx::SqlitePool) -> CommandHandler {
    let events = event_bus::new_bus(64);
    CommandHandler::new(pool.clone(), events, WorkQueue::new(pool))
}

#[tokio::test]
async fn proposal_088_mcp_report_exposes_code_writer_completion_receipts() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let (run_id, _stage_execution_id, agent_execution_id, receipt_id) = seed_receipt(&pool).await;
    let handler = make_command_handler(pool.clone());
    let principal = auth::Principal::new("test-operator", auth::PrincipalClass::Operator);

    let result = reports::execute(
        "reports.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &handler,
        &principal,
    )
    .await
    .unwrap();
    let reports = result["reports"].as_array().expect("reports array");
    let mcp_truth = reports
        .iter()
        .find(|report| report["report_kind"] == serde_json::json!("mcp_execution_truth"))
        .expect("mcp execution truth report");

    let receipt = &mcp_truth["code_writer_completion_receipts"][0];
    assert_eq!(receipt["receipt"]["id"], receipt_id);
    assert_eq!(
        receipt["receipt"]["agent_execution_id"],
        agent_execution_id.to_string()
    );
    assert_eq!(
        receipt["receipt"]["ingestion_boundary_failure"],
        "extraction_input_truncated"
    );
    assert_eq!(
        receipt["receipt"]["completion_turn_result"],
        "unknown_future_completion_result"
    );
    assert_eq!(receipt["receipt"]["provider_runtime_family"], "junie_acp");
    assert_eq!(
        receipt["receipt"]["completion_boundary_subtype"],
        "junie_repair_outputs_partially_materialized"
    );
    assert_eq!(receipt["receipt"]["runtime_preflight_phase"], "passed");
    let final_payload: serde_json::Value = serde_json::from_str(
        receipt["receipt"]["final_completion_payload_capture_json"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        final_payload["redacted_text_artifact_path"],
        ".chainworks/p090/final-payload.redacted.txt"
    );
    assert_eq!(
        final_payload["failure_envelope_authority"],
        "provider_claim_rejected"
    );
    let settlement_rows = receipt["settlement_rows"].as_array().unwrap();
    assert_eq!(settlement_rows.len(), 2);
    let accepted = settlement_rows
        .iter()
        .find(|row| row["output_name"] == "implementation_progress")
        .unwrap();
    assert_eq!(accepted["decision"], "accepted");
    assert_eq!(accepted["source_generation_owner"], "agent");
    assert_eq!(
        accepted["active_pointer_generation_id"],
        "session-generation-p090"
    );
    assert_eq!(
        receipt["text_captures"][0]["completion_text_capture_source"],
        "streamed_update_tail"
    );
    assert_eq!(
        receipt["text_captures"][0]["extraction_input_truncated"],
        true
    );
    assert_eq!(receipt["output_decisions"][0]["validation_status"], "fresh");
    assert_eq!(
        receipt["output_decisions"][0]["rejection_reason"],
        "unknown_future_rejection"
    );

    let execution_receipt = &mcp_truth["agent_executions"][0]["code_writer_completion_receipt"];
    assert_eq!(execution_receipt["status"]["value"], "failed");
    assert_eq!(execution_receipt["completion_turn_result"]["known"], false);

    let implementation_completion = &mcp_truth["implementationCompletion"];
    assert_eq!(implementation_completion["status"]["value"], "failed");
    assert_eq!(implementation_completion["status"]["known"], true);
    assert_eq!(
        implementation_completion["ingestion_boundary_failure"]["value"],
        "extraction_input_truncated"
    );
    assert_eq!(
        implementation_completion["completion_turn_result"]["value"],
        "unknown"
    );
    assert_eq!(
        implementation_completion["completion_turn_result"]["raw"],
        "unknown_future_completion_result"
    );
    assert_eq!(
        implementation_completion["completion_turn_result"]["known"],
        false
    );
    assert_eq!(
        implementation_completion["completion_boundary_subtype"]["value"],
        "junie_repair_outputs_partially_materialized"
    );
    assert_eq!(
        implementation_completion["completion_boundary_subtype"]["known"],
        true
    );
    assert_eq!(
        implementation_completion["provider_runtime_family"],
        "junie_acp"
    );
    assert_eq!(
        implementation_completion["runtime_preflight_phase"],
        "passed"
    );
    assert_eq!(
        implementation_completion["failure_envelope_authority"],
        "provider_claim_rejected"
    );
    assert!(implementation_completion["engine_failure_envelope_json"]
        .as_str()
        .unwrap()
        .contains("code_writer_engine_failure.v1"));
    assert!(implementation_completion["repair_failure_envelope_json"]
        .as_str()
        .unwrap()
        .contains("code_writer_repair_failure.v1"));
    assert_eq!(
        implementation_completion["repair_materialization_mode"],
        "staged_per_output"
    );
    assert_eq!(
        implementation_completion["next_operator_action"]["value"],
        "unknown"
    );
    assert_eq!(
        implementation_completion["completion_text_captures"][0]["completion_text_capture_source"],
        "streamed_update_tail"
    );
    assert_eq!(
        mcp_truth["agent_executions"][0]["code_writer_completion_receipt"]["status"]["value"],
        "failed"
    );
}

#[tokio::test]
async fn proposal_088_mcp_runs_get_and_list_expose_implementation_completion() {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let (run_id, _stage_execution_id, _agent_execution_id, _receipt_id) = seed_receipt(&pool).await;
    let handler = make_command_handler(pool.clone());
    let principal = auth::Principal::new("test-operator", auth::PrincipalClass::Operator);

    let run_get = mcp_runs::execute(
        "runs.get",
        serde_json::json!({ "run_id": run_id.to_string() }),
        &pool,
        &handler,
        &principal,
    )
    .await
    .unwrap();
    assert_eq!(
        run_get["implementationCompletion"]["status"]["value"],
        "failed"
    );
    assert_eq!(
        run_get["implementationCompletion"]["completion_turn_result"]["known"],
        false
    );
    assert_eq!(
        run_get["implementationCompletion"]["completion_boundary_subtype"]["value"],
        "junie_repair_outputs_partially_materialized"
    );

    // runs.list is projection-based (P087): rebuild projections so implementationCompletion is baked in.
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();

    let run_list = mcp_runs::execute(
        "runs.list",
        serde_json::json!({}),
        &pool,
        &handler,
        &principal,
    )
    .await
    .unwrap();
    let listed = run_list
        .as_array()
        .expect("runs.list array")
        .iter()
        .find(|item| item["id"] == serde_json::json!(run_id.to_string()))
        .expect("seeded run listed");
    assert_eq!(
        listed["implementationCompletion"]["ingestion_boundary_failure"]["value"],
        "extraction_input_truncated"
    );
    assert_eq!(
        listed["implementationCompletion"]["completion_boundary_subtype"]["value"],
        "junie_repair_outputs_partially_materialized"
    );
}

#[tokio::test]
async fn proposal_088_mcp_runs_list_uses_projected_implementation_completion_without_receipt_lookup(
) {
    let pool = create_pool("sqlite::memory:").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    let (run_id, _stage_execution_id, _agent_execution_id, _receipt_id) = seed_receipt(&pool).await;
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();

    sqlx::query("DELETE FROM code_writer_completion_receipts WHERE run_id = ?1")
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();

    let handler = make_command_handler(pool.clone());
    let principal = auth::Principal::new("test-operator", auth::PrincipalClass::Operator);
    let run_list = mcp_runs::execute(
        "runs.list",
        serde_json::json!({}),
        &pool,
        &handler,
        &principal,
    )
    .await
    .unwrap();
    let listed = run_list
        .as_array()
        .expect("runs.list array")
        .iter()
        .find(|item| item["id"] == serde_json::json!(run_id.to_string()))
        .expect("seeded run listed");

    assert_eq!(
        listed["implementationCompletion"]["ingestion_boundary_failure"]["value"],
        "extraction_input_truncated"
    );
    assert_eq!(
        listed["implementationCompletion"]["completion_boundary_subtype"]["value"],
        "junie_repair_outputs_partially_materialized"
    );
}
