#[path = "../../../test-support/northbound/closeout.rs"]
mod fixtures;
use fixtures::seed_run_with_closeout_summary;

fn principal(class: auth::PrincipalClass) -> auth::Principal {
    auth::Principal::new("p077-test", class)
}

fn make_handler(pool: &sqlx::PgPool) -> engine::command_handler::CommandHandler {
    engine::command_handler::CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(16),
        engine::work_queue::WorkQueue::new(pool.clone()),
    )
}

fn assert_closeout_summary(entry: &serde_json::Value, fingerprint_hash: &str) {
    assert_eq!(
        entry["implementation_closeout_readiness_summary"],
        entry["closeout_readiness_summary"]
    );
    let summary = &entry["implementation_closeout_readiness_summary"];
    assert_eq!(summary["readiness_generation_id"], "readiness-gen-p077");
    assert_eq!(summary["readiness_status"], "ready");
    assert_eq!(summary["readiness_decision"], "enter_manual_release");
    assert_eq!(summary["gate_generation_id"], "gate-gen-p077");
    assert_eq!(summary["gate_status"], "passed");
    assert_eq!(summary["fingerprint_hash"], fingerprint_hash);
}

async fn find_listed_run(
    pool: &sqlx::PgPool,
    handler: &engine::command_handler::CommandHandler,
    run_id: domain::ids::RunId,
) -> serde_json::Value {
    let list_payload = mcp_server::tools::runs::execute(
        "runs.list",
        serde_json::json!({}),
        pool,
        handler,
        &principal(auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();
    list_payload
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == run_id.to_string())
        .expect("seeded run must appear in runs.list")
        .clone()
}

#[tokio::test]
async fn runs_get_and_list_expose_p077_documented_and_legacy_closeout_summary_names() {
    let (pool, run_id, fingerprint_hash) = seed_run_with_closeout_summary().await;
    let handler = make_handler(&pool);

    let get_payload = mcp_server::tools::runs::execute(
        "runs.get",
        serde_json::json!({"run_id": run_id.to_string()}),
        &pool,
        &handler,
        &principal(auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();
    assert_closeout_summary(&get_payload, &fingerprint_hash);

    // runs.list is projection-based (P087): rebuild projections so closeout summary is baked in.
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();

    let listed = find_listed_run(&pool, &handler, run_id).await;
    assert_closeout_summary(&listed, &fingerprint_hash);
}

#[tokio::test]
async fn runs_list_uses_projected_p077_closeout_summary_without_detail_lookup() {
    let (pool, run_id, fingerprint_hash) = seed_run_with_closeout_summary().await;
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();

    sqlx::query("DELETE FROM closeout_gate_generations WHERE run_id = $1")
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();

    let handler = make_handler(&pool);
    let listed = find_listed_run(&pool, &handler, run_id).await;
    assert_closeout_summary(&listed, &fingerprint_hash);
}

#[tokio::test]
async fn reports_get_exposes_p077_documented_and_legacy_closeout_summary_names() {
    let (pool, run_id, fingerprint_hash) = seed_run_with_closeout_summary().await;
    let handler = make_handler(&pool);

    let payload = mcp_server::tools::reports::execute(
        "reports.get",
        serde_json::json!({"run_id": run_id.to_string()}),
        &pool,
        &handler,
        &principal(auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();
    let mcp_truth = payload["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|report| report["report_kind"] == "mcp_execution_truth")
        .expect("mcp_execution_truth report must be present");

    assert_closeout_summary(mcp_truth, &fingerprint_hash);
}
