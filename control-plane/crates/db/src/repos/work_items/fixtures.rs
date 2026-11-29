use chrono::{DateTime, Utc};
use domain::agent::{AgentStatus, ArtifactSourceClaimState};
use domain::artifact_contracts::ArtifactSourceGenerationClaimKey;
use domain::ids::{AgentExecutionId, RunId, StageExecutionId};
use sqlx::SqlitePool;

use crate::work_item::{WorkItem, WorkItemKind, WorkItemStatus};

pub(super) struct RunSeed<'a> {
    pub(super) idea_id: &'a str,
    pub(super) title: &'a str,
    pub(super) body: &'a str,
    pub(super) workflow_id: &'a str,
    pub(super) workflow_title: &'a str,
}

impl<'a> RunSeed<'a> {
    pub(super) fn new(idea_id: &'a str, title: &'a str) -> Self {
        Self {
            idea_id,
            title,
            body: "body",
            workflow_id: "wf",
            workflow_title: "Workflow",
        }
    }

    pub(super) async fn insert(&self, pool: &SqlitePool, run_id: RunId, at: &str) {
        sqlx::query("INSERT INTO ideas (id, title, body, status, created_at) VALUES (?1, ?2, ?3, 'active', ?4)")
            .bind(self.idea_id)
            .bind(self.title)
            .bind(self.body)
            .bind(at)
            .execute(pool)
            .await
            .expect("insert idea");
        sqlx::query(
            "INSERT INTO runs (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at)
             VALUES (?1, ?2, 'running', ?3, ?4, '/tmp/ws', '/tmp/artifacts', ?5)"
        )
        .bind(run_id.to_string())
        .bind(self.idea_id)
        .bind(self.workflow_id)
        .bind(self.workflow_title)
        .bind(at)
        .execute(pool)
        .await
        .expect("insert run");
    }
}

pub(super) async fn insert_running_stage(
    pool: &SqlitePool,
    run: RunId,
    stage: StageExecutionId,
    identity: (&str, &str),
    iteration: i64,
    attempt: i64,
    at: &str,
) {
    let (stage_id, label) = identity;
    sqlx::query(
        "INSERT INTO stage_executions (id, run_id, stage_id, label, status, iteration, attempt_number, started_at)
         VALUES (?1, ?2, ?3, ?4, 'running', ?5, ?6, ?7)"
    )
    .bind(stage.to_string())
    .bind(run.to_string())
    .bind(stage_id)
    .bind(label)
    .bind(iteration)
    .bind(attempt)
    .bind(at)
    .execute(pool)
    .await
    .expect("insert stage execution");
}

pub(super) async fn insert_codex_agent(
    pool: &SqlitePool,
    id: AgentExecutionId,
    stage: StageExecutionId,
    agent: &str,
    status: AgentStatus,
    at: &str,
) {
    let completed_at = (status != AgentStatus::Running).then_some(at);
    sqlx::query(
        "INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, status, started_at, completed_at)
         VALUES (?1, ?2, ?3, 'codex', ?4, ?5, ?6)"
    )
    .bind(id.to_string())
    .bind(stage.to_string())
    .bind(agent)
    .bind(status.to_string())
    .bind(at)
    .bind(completed_at)
    .execute(pool)
    .await
    .expect("insert agent execution");
}

pub(super) fn running_invoke(
    id: &str,
    run: RunId,
    stage_id: &str,
    at: DateTime<Utc>,
    payload: String,
) -> WorkItem {
    WorkItem {
        id: id.to_owned(),
        kind: WorkItemKind::InvokeAgent,
        payload_json: payload,
        status: WorkItemStatus::Running,
        run_id: Some(run),
        stage_id: Some(stage_id.to_owned()),
        created_at: at,
        scheduled_at: at,
        attempt_count: 1,
        last_error: None,
    }
}

pub(super) fn advance_item(id: &str, run: RunId, at: DateTime<Utc>, payload: String) -> WorkItem {
    WorkItem {
        id: id.to_owned(),
        kind: WorkItemKind::AdvanceRun,
        payload_json: payload,
        status: WorkItemStatus::Pending,
        run_id: Some(run),
        stage_id: None,
        created_at: at,
        scheduled_at: at,
        attempt_count: 0,
        last_error: None,
    }
}

pub(super) fn closed_claim(
    key: ArtifactSourceGenerationClaimKey,
    generation: String,
    now: DateTime<Utc>,
) -> domain::artifact_contracts::ArtifactSourceGenerationClaim {
    domain::artifact_contracts::ArtifactSourceGenerationClaim {
        key,
        current_session_generation_id: Some(generation),
        claim_state: ArtifactSourceClaimState::Closed,
        superseding_work_item_id: None,
        superseded_by_agent_execution_id: None,
        supersession_journal_id: None,
        superseded_at: None,
        closed_at: Some(now),
        created_at: now,
        updated_at: now,
    }
}
