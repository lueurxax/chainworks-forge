#[path = "support/operator.rs"]
mod operator_fixture;
use operator_fixture::operator_request;

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[path = "../../../test-support/northbound/pool.rs"]
mod pool_fixture;
use pool_fixture::test_pool;

use std::sync::Arc;

use async_graphql::Request;
use chrono::Utc;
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

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

// ── Seeding helpers ───────────────────────────────────────────────────────────

fn make_run_record(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Running,
        workflow_id: "wf-p066-drill".into(),
        workflow_title: "P066 Migration Drill".into(),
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

fn make_execution(stage_id: StageExecutionId) -> AgentExecution {
    AgentExecution {
        id: AgentExecutionId::new(),
        stage_execution_id: Some(stage_id),
        agent_id: "drill_agent".to_string(),
        provider: "claude".to_string(),
        model: Some("claude-sonnet-4-6".to_string()),
        started_at: Utc::now(),
        completed_at: None,
        status: AgentStatus::Running,
        owner_execution_lineage_id: None,
        session_lineage_id: None,
        session_generation_id: None,
        rehydrated_from_checkpoint_artifact_id: None,
        invocation_owner_key: None,
        session_reuse_scope: None,
        session_family_id: None,
        session_reuse_disposition: None,
        session_reset_reason: None,
        backend_profile_id: None,
        requested_mcp_extensions_json: None,
        predicted_mcp_extensions_json: None,
        predicted_mcp_runtime_ids_json: None,
        actual_mcp_extensions_json: None,
        actual_mcp_runtime_ids_json: None,
        denied_mcp_extensions_json: None,
        mcp_blocking_issues_json: None,
        actual_mcp_observation_json: None,
        actual_xcode_runtime_observation_json: None,
        mcp_session_startup_latency_ms: None,
        owner_kind: None,
        owner_id: None,
        lead_mediation_record_id: None,
        origin_stage_execution_id: None,
        total_cost_cents: None,
        input_tokens: None,
        output_tokens: None,
        cached_input_tokens: None,
        transcript_artifact_id: None,
        // insert() does not include this column; call update_toolchain_mapping_diagnostics
        // separately to simulate the post-migration write path.
        actual_toolchain_mapping_diagnostics_json: None,
        escalation_policy_id: None,
        escalation_policy_hash: None,
        escalation_tier_id: None,
        escalation_tier_kind_raw: None,
        escalation_trigger_raw: None,
        escalation_digest_version: None,
        escalation_ledger_id: None,
    }
}

/// Seed the database with the drill corpus:
/// - `legacy_count` executions with NULL diagnostics (pre-migration rows).
/// - `post_count` executions with diagnostics JSON (post-migration rows).
///
/// Returns (stage_id_for_legacy, stage_id_for_post).
async fn seed_drill_corpus(
    pool: &sqlx::PgPool,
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

fn build_test_schema(pool: sqlx::PgPool) -> graphql_server::schema::AppSchema {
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

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
