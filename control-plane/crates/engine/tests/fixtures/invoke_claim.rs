use chrono::Utc;
use domain::commands::{Command, RetryStageCmd};
use domain::ids::{AgentExecutionId, IdeaId, RunId};
use domain::run::{Run, RunStatus};
use engine::{
    command_handler::CommandHandler, event_bus, recovery::RecoveryService, work_queue::WorkQueue,
};

pub(super) fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Running,
        workflow_id: "wf".into(),
        workflow_title: "Workflow".into(),
        workspace_root: "/tmp/workspace".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        current_state: Some("implementation".into()),
        ..crate::test_records::run()
    }
}

pub(super) fn command_handler(pool: &sqlx::SqlitePool) -> CommandHandler {
    CommandHandler::new(
        pool.clone(),
        event_bus::new_bus(16),
        WorkQueue::new(pool.clone()),
    )
}

pub(super) fn recovery_service(pool: &sqlx::SqlitePool) -> RecoveryService {
    RecoveryService::new(
        pool.clone(),
        WorkQueue::new(pool.clone()),
        event_bus::new_bus(16),
    )
}

pub(super) fn test_agent_catalog_yaml_path() -> String {
    format!(
        "{}/../../../examples/agents/agents.yaml",
        env!("CARGO_MANIFEST_DIR")
    )
}

pub(super) fn retry_command(
    run_id: RunId,
    stage_id: &str,
    consume_quota_budget_now: bool,
    agent_execution_id: Option<AgentExecutionId>,
) -> Command {
    Command::RetryStage(RetryStageCmd {
        run_id,
        stage_id: stage_id.into(),
        consume_quota_budget_now,
        agent_execution_id,
        legacy_discovery_override_policy: None,
        legacy_discovery_override_reason: None,
        operator_instruction: None,
        request_id: Some(uuid::Uuid::new_v4().to_string()),
    })
}
