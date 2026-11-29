use std::sync::Arc;

use async_graphql::Request;
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::build_schema;

#[path = "../../../test-support/northbound/closeout.rs"]
mod fixtures;
use fixtures::seed_run_with_closeout_summary;

#[tokio::test]
async fn graphql_run_detail_exposes_p077_documented_and_legacy_closeout_summary_names() {
    let (pool, run_id, fingerprint_hash) = seed_run_with_closeout_summary().await;
    let events = event_bus::new_bus(16);
    let handler = Arc::new(CommandHandler::new(
        pool.clone(),
        events.clone(),
        WorkQueue::new(pool.clone()),
    ));
    let schema = build_schema(
        pool,
        handler,
        events.clone(),
        auth::PrincipalTable::test_fixture(),
        LifecycleReporter::new(15, "test-build", events.clone()),
    );

    let response = schema
        .execute(
            Request::new(format!(
                r#"{{
                    run(id: "{run_id}") {{
                        closeoutReadinessSummaryJson
                        implementationCloseoutReadinessSummary
                    }}
                }}"#
            ))
            .data(auth::Principal::new(
                "operator",
                auth::PrincipalClass::Operator,
            )),
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "graphql errors: {:?}",
        response.errors
    );
    let data = response.data.into_json().unwrap();
    let run = data.get("run").unwrap();
    let legacy = &run["closeoutReadinessSummaryJson"];
    let documented = &run["implementationCloseoutReadinessSummary"];

    assert_eq!(documented, legacy);
    assert_eq!(documented["readiness_generation_id"], "readiness-gen-p077");
    assert_eq!(documented["readiness_status"], "ready");
    assert_eq!(documented["readiness_decision"], "enter_manual_release");
    assert_eq!(documented["gate_generation_id"], "gate-gen-p077");
    assert_eq!(documented["gate_status"], "passed");
    assert_eq!(documented["fingerprint_hash"], fingerprint_hash);
}
