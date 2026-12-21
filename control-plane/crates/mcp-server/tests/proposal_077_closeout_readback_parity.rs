use chrono::Utc;
use db::repos::{closeout, ideas, runs};
use domain::closeout_readiness::{
    CloseoutFingerprint, CloseoutReadiness, CloseoutReadinessDecision, CloseoutReadinessStatus,
};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{IdeaId, RunId};
use domain::proposal_gate_result::{ProposalGateResult, ProposalGateStatus};
use domain::run::{Run, RunStatus};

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

fn principal(class: auth::PrincipalClass) -> auth::Principal {
    auth::Principal::new("p077-test", class)
}

fn assert_summary_fields(summary: &serde_json::Value, fingerprint_hash: &str) {
    assert_eq!(summary["readiness_generation_id"], "readiness-gen-p077");
    assert_eq!(summary["readiness_status"], "ready");
    assert_eq!(summary["readiness_decision"], "enter_manual_release");
    assert_eq!(summary["gate_generation_id"], "gate-gen-p077");
    assert_eq!(summary["gate_status"], "passed");
    assert_eq!(summary["fingerprint_hash"], fingerprint_hash);
}

#[tokio::test]
async fn runs_get_and_list_expose_p077_documented_and_legacy_closeout_summary_names() {
    let (pool, run_id, fingerprint_hash) = seed_run_with_closeout_summary().await;
    let handler = engine::command_handler::CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(16),
        engine::work_queue::WorkQueue::new(pool.clone()),
    );

    let get_payload = mcp_server::tools::runs::execute(
        "runs.get",
        serde_json::json!({"run_id": run_id.to_string()}),
        &pool,
        &handler,
        &principal(auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();
    assert_eq!(
        get_payload["implementation_closeout_readiness_summary"],
        get_payload["closeout_readiness_summary"]
    );
    assert_summary_fields(
        &get_payload["implementation_closeout_readiness_summary"],
        &fingerprint_hash,
    );

    // runs.list is projection-based (P087): rebuild projections so closeout summary is baked in.
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();

    let list_payload = mcp_server::tools::runs::execute(
        "runs.list",
        serde_json::json!({}),
        &pool,
        &handler,
        &principal(auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();
    let listed = list_payload
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == run_id.to_string())
        .expect("seeded run must appear in runs.list");
    assert_eq!(
        listed["implementation_closeout_readiness_summary"],
        listed["closeout_readiness_summary"]
    );
    assert_summary_fields(
        &listed["implementation_closeout_readiness_summary"],
        &fingerprint_hash,
    );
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

    let handler = engine::command_handler::CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(16),
        engine::work_queue::WorkQueue::new(pool.clone()),
    );
    let list_payload = mcp_server::tools::runs::execute(
        "runs.list",
        serde_json::json!({}),
        &pool,
        &handler,
        &principal(auth::PrincipalClass::Operator),
    )
    .await
    .unwrap();
    let listed = list_payload
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == run_id.to_string())
        .expect("seeded run must appear in runs.list");

    assert_eq!(
        listed["implementation_closeout_readiness_summary"],
        listed["closeout_readiness_summary"]
    );
    assert_summary_fields(
        &listed["implementation_closeout_readiness_summary"],
        &fingerprint_hash,
    );
}

#[tokio::test]
async fn reports_get_exposes_p077_documented_and_legacy_closeout_summary_names() {
    let (pool, run_id, fingerprint_hash) = seed_run_with_closeout_summary().await;
    let handler = engine::command_handler::CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(16),
        engine::work_queue::WorkQueue::new(pool.clone()),
    );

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

    assert_eq!(
        mcp_truth["implementation_closeout_readiness_summary"],
        mcp_truth["closeout_readiness_summary"]
    );
    assert_summary_fields(
        &mcp_truth["implementation_closeout_readiness_summary"],
        &fingerprint_hash,
    );
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
