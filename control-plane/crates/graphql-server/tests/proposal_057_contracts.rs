#[path = "support/operator.rs"]
mod operator_fixture;
use operator_fixture::operator_request;

use async_graphql::Request;
use chrono::Utc;
use db::repos::{artifact_contracts, ideas, runs};
use domain::artifact_contracts::{ActiveArtifactGenerationInput, ArtifactContractOverrideInput};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{ArtifactId, IdeaId, RunId};
use domain::run::{Run, RunStatus};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::build_schema;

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

#[path = "../../../test-support/northbound/contracts.rs"]
mod fixtures;
use fixtures::test_pool;

async fn seed_p094_boundary_status(pool: &sqlx::PgPool, run_id: RunId) {
    fixtures::seed_p094_boundary_status(pool, run_id, "p094-graphql").await;
}

#[tokio::test]
async fn proposal_057_graphql_run_detail_exposes_canonical_artifact_contract_truth() {
    let pool = test_pool().await;
    let run_id = fixtures::seed_run(&pool, None).await;
    fixtures::seed_prepush_generation(&pool, run_id).await;
    fixtures::seed_audit_override(&pool, run_id, "journal-1").await;

    let schema = make_schema(pool);
    let response = operator_request(&schema, format!(
                r#"{{ run(id: "{}") {{ activeArtifactIndexJson runStateProjectionJson operatorOverridesJson }} }}"#,
                run_id
            )).await;
    assert!(
        response.errors.is_empty(),
        "graphql errors: {:?}",
        response.errors
    );
    let data = response.data.into_json().unwrap();
    let run = data.get("run").unwrap();
    let active: serde_json::Value = serde_json::from_str(
        run.get("activeArtifactIndexJson")
            .and_then(serde_json::Value::as_str)
            .unwrap(),
    )
    .unwrap();
    let overrides: serde_json::Value = serde_json::from_str(
        run.get("operatorOverridesJson")
            .and_then(serde_json::Value::as_str)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(active["contracts"]["prepush_review_v1"]["status"], "pass");
    assert_eq!(overrides[0]["to_status"], "implemented");
}

#[tokio::test]
async fn proposal_094_graphql_run_detail_exposes_boundary_readback() {
    let pool = test_pool().await;
    let run_id = fixtures::seed_run(&pool, Some("p094-graphql")).await;
    seed_p094_boundary_status(&pool, run_id).await;

    let schema = make_schema(pool);
    let response = operator_request(
        &schema,
        format!(
            r#"{{ run(id: "{}") {{ p094BoundaryReadbackJson }} }}"#,
            run_id
        ),
    )
    .await;
    assert!(
        response.errors.is_empty(),
        "graphql errors: {:?}",
        response.errors
    );
    let data = response.data.into_json().unwrap();
    assert_eq!(
        data["run"]["p094BoundaryReadbackJson"]["blocker_boundary_status"]["primary_owner_class"],
        "external_evidence"
    );
    assert_eq!(
        data["run"]["p094BoundaryReadbackJson"]["blocker_boundary_status"]
            ["allowed_workflow_routes"],
        serde_json::json!(["state_9_blocker_boundary_approval"])
    );
    assert_eq!(
        data["run"]["p094BoundaryReadbackJson"]["blocker_boundary_status"]["blockers"][0]
            ["blocker_signature_id"],
        "sig-external-proof"
    );
    assert_eq!(
        data["run"]["p094BoundaryReadbackJson"]["blocker_boundary_approval_request"]["status"],
        "requested"
    );
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
