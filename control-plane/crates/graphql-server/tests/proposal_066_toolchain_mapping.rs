/// P066 Phase 0 GraphQL surface tests.
///
/// Covers:
/// - NULL actual_toolchain_mapping_diagnostics_json → legacy_row_unavailable sentinel
/// - Post-migration row with stored JSON → fields exposed correctly (active, disabled_by_policy)
/// - policy_source is always runplan_snapshot or synthesized_legacy (never agent_catalog)
/// - Absolute paths are not exposed on the northbound surface
use std::sync::Arc;

use async_graphql::Request;
use chrono::Utc;
use db::repos::{agent_executions, ideas, runs, stages};
use domain::agent::{AgentExecution, AgentStatus};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::build_schema;

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

#[path = "support/schema.rs"]
mod schema_fixture;
use schema_fixture::make_schema;

use domain::ids::{AgentExecutionId, RunId, StageExecutionId};

#[path = "../../../test-support/northbound/toolchain_mapping.rs"]
mod fixtures;
use fixtures::test_pool;

async fn seed_execution(
    pool: &sqlx::PgPool,
    toolchain_diagnostics_json: Option<&str>,
) -> (RunId, StageExecutionId, AgentExecutionId) {
    fixtures::seed_execution(
        pool,
        toolchain_diagnostics_json,
        "wf-p066",
        "P066 Toolchain Test",
        "P066 test idea",
    )
    .await
}

const FULL_DIAGNOSTIC_FIELDS: &str =
    "mappingState mappingEnabled inactiveReason policySource policyVersion providerFamily version";

async fn stage_with_toolchain_diagnostics(
    schema: &graphql_server::schema::AppSchema,
    stage_id: StageExecutionId,
    fields: &str,
) -> serde_json::Value {
    let query = format!(
        r#"{{ stage(id: "{stage_id}") {{ id executions {{ actualToolchainMappingDiagnostics {{ {fields} }} }} }} }}"#
    );
    let response = operator_request(schema, query).await;
    assert!(
        response.errors.is_empty(),
        "graphql errors: {:?}",
        response.errors
    );
    response.data.into_json().unwrap()
}

/// P066: NULL diagnostics column → legacy_row_unavailable sentinel is synthesized.
/// Matches normative example graphql_legacy from proposal §normative_examples.
#[tokio::test]
async fn p066_null_toolchain_diagnostics_synthesizes_legacy_row_unavailable() {
    let pool = test_pool().await;
    let (_, stage_id, _) = seed_execution(&pool, None::<&str>).await;
    let schema = make_schema(pool);

    let data = stage_with_toolchain_diagnostics(&schema, stage_id, FULL_DIAGNOSTIC_FIELDS).await;
    let diag = &data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"];

    assert_eq!(
        diag["mappingState"], "legacy_row_unavailable",
        "NULL column must synthesize legacy_row_unavailable"
    );
    assert_eq!(
        diag["mappingEnabled"], false,
        "legacy sentinel must have mappingEnabled=false"
    );
    assert_eq!(
        diag["inactiveReason"], "legacy_row",
        "legacy sentinel must have inactiveReason=legacy_row"
    );
    assert_eq!(
        diag["policySource"], "synthesized_legacy",
        "legacy sentinel must have policySource=synthesized_legacy"
    );
    assert!(
        diag["policyVersion"].is_null(),
        "legacy sentinel policyVersion must be null"
    );
    assert_eq!(
        diag["providerFamily"], "unknown",
        "legacy sentinel providerFamily must be unknown"
    );
    assert_eq!(diag["version"], 1, "diagnostics doc version must be 1");
}

/// P066: Stored disabled_by_policy JSON → fields exposed correctly.
/// policy_source must be runplan_snapshot (never agent_catalog).
#[tokio::test]
async fn p066_disabled_by_policy_diagnostics_exposed_correctly() {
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
    let (_, stage_id, exec_id) = seed_execution(&pool, Some(diagnostics_json.as_str())).await;
    let schema = make_schema(pool.clone());

    let data = stage_with_toolchain_diagnostics(&schema, stage_id, FULL_DIAGNOSTIC_FIELDS).await;
    let diag = &data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"];

    assert_eq!(diag["mappingState"], "disabled_by_policy");
    assert_eq!(diag["mappingEnabled"], false);
    assert_eq!(diag["inactiveReason"], "policy_disabled");
    assert_eq!(
        diag["policySource"], "runplan_snapshot",
        "authoritative policy_source must be runplan_snapshot, not agent_catalog"
    );
    assert_eq!(diag["policyVersion"], 1);
    assert_eq!(diag["providerFamily"], "claude");
    assert_eq!(diag["version"], 1);

    // policy_source must never be "agent_catalog" per DEC-003.
    assert_ne!(
        diag["policySource"], "agent_catalog",
        "agent_catalog must never be an authoritative policy_source"
    );

    let _ = exec_id; // used in seeding
}

/// P066: Stored active mapping JSON → fields exposed correctly.
/// Matches normative example graphql_active from proposal §normative_examples (key fields only).
#[tokio::test]
async fn p066_active_mapping_diagnostics_exposed_correctly() {
    let diagnostics_json = serde_json::json!({
        "version": 1,
        "mapping_state": "active",
        "mapping_enabled": true,
        "inactive_reason": null,
        "policy_source": "runplan_snapshot",
        "policy_version": 1,
        "provider_family": "xcode"
    })
    .to_string();

    let pool = test_pool().await;
    let (_, stage_id, _) = seed_execution(&pool, Some(diagnostics_json.as_str())).await;
    let schema = make_schema(pool);

    let data = stage_with_toolchain_diagnostics(&schema, stage_id, FULL_DIAGNOSTIC_FIELDS).await;
    let diag = &data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"];

    assert_eq!(diag["mappingState"], "active");
    assert_eq!(diag["mappingEnabled"], true);
    assert!(
        diag["inactiveReason"].is_null(),
        "active state must have null inactiveReason"
    );
    assert_eq!(diag["policySource"], "runplan_snapshot");
    assert_eq!(diag["policyVersion"], 1);
    assert_eq!(diag["providerFamily"], "xcode");
    assert_eq!(diag["version"], 1);
}

/// P066: Absolute filesystem paths must not be exposed via GraphQL.
/// The northbound surface only exposes structured fields.
#[tokio::test]
async fn p066_absolute_paths_not_exposed_on_graphql_surface() {
    // Include absolute paths in the stored JSON to verify they are not surfaced.
    let diagnostics_json = serde_json::json!({
        "version": 1,
        "mapping_state": "active",
        "mapping_enabled": true,
        "inactive_reason": null,
        "policy_source": "runplan_snapshot",
        "policy_version": 1,
        "provider_family": "xcode",
        "absolute_derived_data_path": "/Users/testuser/toolchain_home/providers/xcode/run-123/xcode/DerivedData",
        "absolute_tmpdir": "/Users/testuser/toolchain_home/providers/xcode/run-123/xcode/tmp"
    })
    .to_string();

    let pool = test_pool().await;
    let (_, stage_id, _) = seed_execution(&pool, Some(diagnostics_json.as_str())).await;
    let schema = make_schema(pool);

    // Only query structured fields — absolute path fields are not on the GQL type.
    let data = stage_with_toolchain_diagnostics(
        &schema,
        stage_id,
        "mappingState mappingEnabled policySource providerFamily version",
    )
    .await;
    let diag_str = data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"].to_string();

    assert!(
        !diag_str.contains("/Users/testuser"),
        "absolute paths must not appear in GraphQL response"
    );
    assert_eq!(
        data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"]["mappingState"],
        "active"
    );
}

/// P066: policy_absent state — agent without toolchain_cache_policy block.
/// inactive_reason=policy_absent, policy_source=runplan_snapshot, policy_version=null.
#[tokio::test]
async fn p066_policy_absent_diagnostics_exposed_correctly() {
    let diagnostics_json = serde_json::json!({
        "version": 1,
        "mapping_state": "policy_absent",
        "mapping_enabled": false,
        "inactive_reason": "policy_absent",
        "policy_source": "runplan_snapshot",
        "policy_version": null,
        "provider_family": "gemini"
    })
    .to_string();

    let pool = test_pool().await;
    let (_, stage_id, _) = seed_execution(&pool, Some(diagnostics_json.as_str())).await;
    let schema = make_schema(pool);

    let data = stage_with_toolchain_diagnostics(&schema, stage_id, FULL_DIAGNOSTIC_FIELDS).await;
    let diag = &data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"];

    assert_eq!(diag["mappingState"], "policy_absent");
    assert_eq!(diag["mappingEnabled"], false);
    assert_eq!(diag["inactiveReason"], "policy_absent");
    assert_eq!(diag["policySource"], "runplan_snapshot");
    assert!(
        diag["policyVersion"].is_null(),
        "policy_absent has no policy_version"
    );
    assert_eq!(diag["providerFamily"], "gemini");
    assert_ne!(
        diag["policySource"], "agent_catalog",
        "DEC-003: agent_catalog must never be authoritative"
    );
}

/// P066: unsupported_family state — provider not covered by P066 mapping.
/// inactive_reason=unsupported_family, mapping_enabled=false.
#[tokio::test]
async fn p066_unsupported_family_diagnostics_exposed_correctly() {
    let diagnostics_json = serde_json::json!({
        "version": 1,
        "mapping_state": "unsupported_family",
        "mapping_enabled": false,
        "inactive_reason": "unsupported_family",
        "policy_source": "runplan_snapshot",
        "policy_version": null,
        "provider_family": "auggie"
    })
    .to_string();

    let pool = test_pool().await;
    let (_, stage_id, _) = seed_execution(&pool, Some(diagnostics_json.as_str())).await;
    let schema = make_schema(pool);

    let data = stage_with_toolchain_diagnostics(
        &schema,
        stage_id,
        "mappingState mappingEnabled inactiveReason policySource version",
    )
    .await;
    let diag = &data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"];

    assert_eq!(diag["mappingState"], "unsupported_family");
    assert_eq!(diag["mappingEnabled"], false);
    assert_eq!(diag["inactiveReason"], "unsupported_family");
    assert_eq!(diag["policySource"], "runplan_snapshot");
}

/// P066: setup_failed state — directory preparation failed before any toolchain work.
/// mapping_enabled=true (mapping was attempted), inactive_reason=null, policy_source=runplan_snapshot.
#[tokio::test]
async fn p066_setup_failed_diagnostics_exposed_correctly() {
    let diagnostics_json = serde_json::json!({
        "version": 1,
        "mapping_state": "setup_failed",
        "mapping_enabled": true,
        "inactive_reason": null,
        "policy_source": "runplan_snapshot",
        "policy_version": 1,
        "provider_family": "xcode"
    })
    .to_string();

    let pool = test_pool().await;
    let (_, stage_id, _) = seed_execution(&pool, Some(diagnostics_json.as_str())).await;
    let schema = make_schema(pool);

    let data = stage_with_toolchain_diagnostics(
        &schema,
        stage_id,
        "mappingState mappingEnabled inactiveReason policySource policyVersion version",
    )
    .await;
    let diag = &data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"];

    assert_eq!(diag["mappingState"], "setup_failed");
    assert_eq!(
        diag["mappingEnabled"], true,
        "setup_failed must have mappingEnabled=true (mapping was attempted before failing)"
    );
    assert!(
        diag["inactiveReason"].is_null(),
        "setup_failed has no inactive_reason"
    );
    assert_eq!(diag["policySource"], "runplan_snapshot");
    assert_eq!(diag["policyVersion"], 1);
    // setup_failed must not be misidentified as queue_timeout
    assert_ne!(diag["mappingState"], "queue_timeout");
}

/// P066: queue_timeout state — per-run Xcode lease wait exceeded deadline.
/// mapping_enabled=true, inactive_reason=null. Must NOT be setup_failed.
#[tokio::test]
async fn p066_queue_timeout_diagnostics_exposed_correctly() {
    let diagnostics_json = serde_json::json!({
        "version": 1,
        "mapping_state": "queue_timeout",
        "mapping_enabled": true,
        "inactive_reason": null,
        "policy_source": "runplan_snapshot",
        "policy_version": 1,
        "provider_family": "xcode"
    })
    .to_string();

    let pool = test_pool().await;
    let (_, stage_id, _) = seed_execution(&pool, Some(diagnostics_json.as_str())).await;
    let schema = make_schema(pool);

    let data = stage_with_toolchain_diagnostics(
        &schema,
        stage_id,
        "mappingState mappingEnabled inactiveReason policySource policyVersion version",
    )
    .await;
    let diag = &data["stage"]["executions"][0]["actualToolchainMappingDiagnostics"];

    assert_eq!(diag["mappingState"], "queue_timeout");
    assert_eq!(
        diag["mappingEnabled"], true,
        "queue_timeout implies mapping was enabled"
    );
    assert!(
        diag["inactiveReason"].is_null(),
        "queue_timeout has no inactive_reason"
    );
    assert_eq!(diag["policySource"], "runplan_snapshot");
    // queue_timeout must not be misidentified as setup_failed (DEC-007)
    assert_ne!(
        diag["mappingState"], "setup_failed",
        "DEC-007: queue_timeout is not a setup failure"
    );
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
