/// P066 Phase 0 DB integration tests.
///
/// Covers:
/// - Migration 037 adds actual_toolchain_mapping_diagnostics_json column
/// - Column is nullable, new rows default to NULL
/// - update_toolchain_mapping_diagnostics writes and reads back correctly
/// - find_by_id returns the stored JSON
#[path = "../../domain/test-support/records.rs"]
mod test_records;

use chrono::Utc;
use db::pool::create_pool;
use db::repos::{agent_executions, ideas, runs, stages};
use domain::agent::{AgentExecution, AgentStatus};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};

async fn setup_db() -> sqlx::SqlitePool {
    let pool = create_pool("sqlite::memory:")
        .await
        .expect("in-memory pool failed");
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

async fn seed_execution(pool: &sqlx::SqlitePool) -> AgentExecutionId {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_id = StageExecutionId::new();
    let exec_id = AgentExecutionId::new();

    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "P066 test".into(),
            body: "body".into(),
            status: IdeaStatus::Active,
            created_at: Utc::now(),
            ..test_records::idea()
        },
    )
    .await
    .unwrap();

    runs::insert(
        pool,
        &Run {
            id: run_id,
            idea_id,
            status: RunStatus::Running,
            workflow_id: "wf-p066".into(),
            workflow_title: "P066".into(),
            workspace_root: "/tmp/ws".into(),
            artifact_root: "/tmp/art".into(),
            started_at: Utc::now(),
            ..test_records::run()
        },
    )
    .await
    .unwrap();

    stages::insert(
        pool,
        &StageExecution {
            id: stage_id,
            run_id,
            stage_id: "state_1".into(),
            label: "State 1".into(),
            status: StageStatus::Running,
            iteration: 1,
            attempt_number: 1,
            started_at: Utc::now(),
            ..test_records::stage_execution()
        },
    )
    .await
    .unwrap();

    agent_executions::insert(
        pool,
        &AgentExecution {
            id: exec_id,
            stage_execution_id: Some(stage_id),
            agent_id: "test_agent".to_string(),
            provider: "claude".to_string(),
            model: Some("claude-sonnet-4-6".to_string()),
            started_at: Utc::now(),
            status: AgentStatus::Running,
            ..test_records::agent_execution()
        },
    )
    .await
    .unwrap();

    exec_id
}

#[tokio::test]
async fn p066_migration_adds_toolchain_diagnostics_column() {
    let pool = setup_db().await;
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('agent_executions')")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        rows.contains(&"actual_toolchain_mapping_diagnostics_json".to_string()),
        "migration 037 should add actual_toolchain_mapping_diagnostics_json column"
    );
}

#[tokio::test]
async fn p066_new_execution_has_null_toolchain_diagnostics() {
    let pool = setup_db().await;
    let exec_id = seed_execution(&pool).await;

    let found = agent_executions::find_by_id(&pool, exec_id)
        .await
        .unwrap()
        .expect("execution should exist");
    assert!(
        found.actual_toolchain_mapping_diagnostics_json.is_none(),
        "new execution without toolchain mapping should have NULL diagnostics"
    );
}

#[tokio::test]
async fn p066_update_toolchain_diagnostics_persists_and_reads_back() {
    let pool = setup_db().await;
    let exec_id = seed_execution(&pool).await;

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

    agent_executions::update_toolchain_mapping_diagnostics(&pool, exec_id, &diagnostics_json)
        .await
        .unwrap();

    let found = agent_executions::find_by_id(&pool, exec_id)
        .await
        .unwrap()
        .expect("execution should exist");
    let stored = found
        .actual_toolchain_mapping_diagnostics_json
        .expect("diagnostics should be non-null after update");

    let parsed: serde_json::Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(
        parsed["mapping_state"].as_str().unwrap(),
        "disabled_by_policy"
    );
    assert_eq!(parsed["mapping_enabled"].as_bool().unwrap(), false);
    assert_eq!(
        parsed["policy_source"].as_str().unwrap(),
        "runplan_snapshot"
    );
}
