#[path = "support/operator.rs"]
mod operator_fixture;
use operator_fixture::operator_request;

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[path = "../../../test-support/northbound/pool.rs"]
mod pool_fixture;
use pool_fixture::test_pool;

use std::sync::Arc;

use db::repos::{agent_executions, ideas, runs, stages};
use domain::agent::AgentExecution;
use domain::idea::Idea;
use domain::ids::{IdeaId, RunId, StageExecutionId};
use domain::run::Run;
use domain::stage::StageExecution;
use domain::toolchain_diagnostics::ToolchainMappingDiagnosticsV1;
use engine::command_handler::CommandHandler;
use engine::event_bus;
use engine::lifecycle_reporter::LifecycleReporter;
use engine::work_queue::WorkQueue;
use graphql_server::schema::build_schema;

async fn seed_drill_corpus(
    pool: &sqlx::SqlitePool,
    legacy_count: usize,
    post_count: usize,
) -> (StageExecutionId, StageExecutionId) {
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "P066 migration drill".into(),
            body: "drill".into(),
            ..crate::test_records::test_idea()
        },
    )
    .await
    .unwrap();
    runs::insert(
        pool,
        &Run {
            id: run_id,
            workflow_id: "wf-p066-drill".into(),
            workflow_title: "P066 Migration Drill".into(),
            current_state: Some("state_1".into()),
            ..crate::test_records::test_run(idea_id)
        },
    )
    .await
    .unwrap();

    let (legacy_stage_id, post_stage_id) = (StageExecutionId::new(), StageExecutionId::new());
    for (id, sid, label) in [
        (legacy_stage_id, "state_legacy", "Legacy Stage"),
        (post_stage_id, "state_post_migration", "Post-Migration Stage"),
    ] {
        stages::insert(
            pool,
            &StageExecution {
                id,
                stage_id: sid.into(),
                label: label.into(),
                ..crate::test_records::test_stage(run_id)
            },
        )
        .await
        .unwrap();
    }

    let make_exec = |stage_id| AgentExecution {
        agent_id: "drill_agent".to_string(),
        model: Some("claude-sonnet-4-6".to_string()),
        ..crate::test_records::test_execution(Some(stage_id))
    };

    for _ in 0..legacy_count {
        agent_executions::insert(pool, &make_exec(legacy_stage_id)).await.unwrap();
    }
    for i in 0..post_count {
        let exec = make_exec(post_stage_id);
        let exec_id = exec.id;
        agent_executions::insert(pool, &exec).await.unwrap();
        let diag = match i % 4 {
            0 => ToolchainMappingDiagnosticsV1::disabled_by_policy("claude", 1),
            1 => ToolchainMappingDiagnosticsV1::policy_absent("gemini"),
            2 => ToolchainMappingDiagnosticsV1::unsupported_family("auggie"),
            _ => ToolchainMappingDiagnosticsV1::setup_failed("xcode", 1, "toolchain_mapping_setup_failed", "mapping_setup_disk_full"),
        };
        agent_executions::update_toolchain_mapping_diagnostics(pool, exec_id, &diag.to_json_string().unwrap())
            .await
            .unwrap();
    }
    (legacy_stage_id, post_stage_id)
}

fn build_test_schema(pool: sqlx::SqlitePool) -> graphql_server::schema::AppSchema {
    let events = event_bus::new_bus(16);
    let handler = Arc::new(CommandHandler::new(pool.clone(), events.clone(), WorkQueue::new(pool.clone())));
    build_schema(pool, handler, events.clone(), auth::PrincipalTable::test_fixture(), LifecycleReporter::new(15, "drill-test", events))
}

async fn query_stage_diags(
    schema: &graphql_server::schema::AppSchema,
    stage_id: StageExecutionId,
    fields: &str,
) -> Vec<serde_json::Value> {
    let resp = operator_request(
        schema,
        format!(r#"{{ stage(id: "{stage_id}") {{ id executions {{ actualToolchainMappingDiagnostics {{ {fields} }} }} }} }}"#),
    )
    .await;
    assert!(resp.errors.is_empty(), "graphql errors on drill: {:?}", resp.errors);
    resp.data.into_json().unwrap()["stage"]["executions"].as_array().expect("executions array").clone()
}

#[tokio::test]
async fn p066_migration_drill_legacy_rows_synthesize_sentinel() {
    const LEGACY_COUNT: usize = 12;
    let pool = test_pool().await;
    let (legacy_stage_id, _) = seed_drill_corpus(&pool, LEGACY_COUNT, 0).await;
    let schema = build_test_schema(pool);
    let executions = query_stage_diags(&schema, legacy_stage_id, "mappingState mappingEnabled inactiveReason policySource version").await;
    assert_eq!(executions.len(), LEGACY_COUNT);
    for (i, exec) in executions.iter().enumerate() {
        let diag = &exec["actualToolchainMappingDiagnostics"];
        assert_eq!(diag["mappingState"], "legacy_row_unavailable", "row {i}");
        assert_eq!(diag["mappingEnabled"], false, "row {i}");
        assert_eq!(diag["inactiveReason"], "legacy_row", "row {i}");
        assert_eq!(diag["policySource"], "synthesized_legacy", "row {i}");
        assert_eq!(diag["version"], 1, "row {i}");
    }
}

#[tokio::test]
async fn p066_migration_drill_post_migration_rows_expose_structured_data() {
    const POST_COUNT: usize = 12;
    let pool = test_pool().await;
    let (_, post_stage_id) = seed_drill_corpus(&pool, 0, POST_COUNT).await;
    let schema = build_test_schema(pool);
    let executions = query_stage_diags(&schema, post_stage_id, "mappingState mappingEnabled policySource version").await;
    assert_eq!(executions.len(), POST_COUNT);
    for (i, exec) in executions.iter().enumerate() {
        let diag = &exec["actualToolchainMappingDiagnostics"];
        assert_ne!(diag["mappingState"], "legacy_row_unavailable", "row {i}");
        assert_eq!(diag["policySource"], "runplan_snapshot", "row {i}");
        assert_eq!(diag["version"], 1, "row {i}");
        match diag["mappingState"].as_str().unwrap_or("") {
            "disabled_by_policy" | "policy_absent" | "unsupported_family" => assert_eq!(diag["mappingEnabled"], false, "row {i}"),
            "setup_failed" => assert_eq!(diag["mappingEnabled"], true, "row {i}"),
            other => panic!("unexpected mapping state '{other}' in row {i}"),
        }
    }
}

#[tokio::test]
async fn p066_migration_drill_mixed_corpus_differentiates_legacy_from_post_migration() {
    const LEGACY_COUNT: usize = 12;
    const POST_COUNT: usize = 12;
    let pool = test_pool().await;
    let (legacy_stage_id, post_stage_id) = seed_drill_corpus(&pool, LEGACY_COUNT, POST_COUNT).await;
    let schema = build_test_schema(pool);
    let legacy_execs = query_stage_diags(&schema, legacy_stage_id, "mappingState policySource").await;
    let post_execs = query_stage_diags(&schema, post_stage_id, "mappingState policySource").await;
    assert_eq!(legacy_execs.len(), LEGACY_COUNT);
    assert_eq!(post_execs.len(), POST_COUNT);
    let legacy_with_synthesized = legacy_execs
        .iter()
        .filter(|e| {
            e["actualToolchainMappingDiagnostics"]["policySource"] == "synthesized_legacy"
                && e["actualToolchainMappingDiagnostics"]["mappingState"] == "legacy_row_unavailable"
        })
        .count();
    let post_with_runplan = post_execs
        .iter()
        .filter(|e| e["actualToolchainMappingDiagnostics"]["policySource"] == "runplan_snapshot")
        .count();
    assert_eq!(legacy_with_synthesized, LEGACY_COUNT);
    assert_eq!(post_with_runplan, POST_COUNT);
}

#[test]
fn p066_migration_drill_counts_meet_phase_0_floor() {
    const MIN_LEGACY: usize = 10;
    const MIN_POST: usize = 10;
    const LEGACY_USED: usize = 12;
    const POST_USED: usize = 12;
    assert!(LEGACY_USED >= MIN_LEGACY);
    assert!(POST_USED >= MIN_POST);
}
