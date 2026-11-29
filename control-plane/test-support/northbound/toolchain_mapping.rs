use chrono::Utc;
use db::repos::{agent_executions, ideas, runs, stages};
use domain::agent::{AgentExecution, AgentStatus};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{AgentExecutionId, IdeaId, RunId, StageExecutionId};
use domain::run::{Run, RunStatus};
use domain::stage::{StageExecution, StageStatus};

#[path = "pool.rs"]
mod pool;
pub(crate) use pool::test_pool;

#[path = "../../crates/domain/test-support/records.rs"]
mod test_records;

fn make_run(run_id: RunId, idea_id: IdeaId, workflow_id: &str, workflow_title: &str) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Running,
        workflow_id: workflow_id.into(),
        workflow_title: workflow_title.into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        current_state: Some("state_1".into()),
        ..test_records::run()
    }
}

pub(crate) async fn seed_execution(
    pool: &sqlx::SqlitePool,
    toolchain_diagnostics_json: Option<&str>,
    workflow_id: &str,
    workflow_title: &str,
    idea_title: &str,
) -> (RunId, StageExecutionId, AgentExecutionId) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();
    let agent_execution_id = AgentExecutionId::new();

    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: idea_title.into(),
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
        &make_run(run_id, idea_id, workflow_id, workflow_title),
    )
    .await
    .unwrap();

    stages::insert(
        pool,
        &StageExecution {
            id: stage_execution_id,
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
            id: agent_execution_id,
            stage_execution_id: Some(stage_execution_id),
            agent_id: "code_writer".to_string(),
            provider: "claude".to_string(),
            model: Some("claude-sonnet-4-6".to_string()),
            started_at: Utc::now(),
            status: AgentStatus::Running,
            ..test_records::agent_execution()
        },
    )
    .await
    .unwrap();

    if let Some(json) = toolchain_diagnostics_json {
        agent_executions::update_toolchain_mapping_diagnostics(pool, agent_execution_id, json)
            .await
            .unwrap();
    }

    (run_id, stage_execution_id, agent_execution_id)
}
