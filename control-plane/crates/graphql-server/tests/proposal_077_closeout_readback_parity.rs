#[path = "support/schema.rs"]
mod schema_fixture;
use schema_fixture::make_schema;

use async_graphql::Request;

#[path = "../../../test-support/northbound/closeout.rs"]
mod fixtures;
use fixtures::seed_run_with_closeout_summary;

#[tokio::test]
async fn graphql_run_detail_exposes_p077_documented_and_legacy_closeout_summary_names() {
    let (pool, run_id, fingerprint_hash) = seed_run_with_closeout_summary().await;
    let schema = make_schema(pool);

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
