//! Frequently persisted test records. The caller owns identity and clock values.
#![allow(dead_code)]

use chrono::{DateTime, Utc};
use domain::{
    idea::Idea,
    ids::{IdeaId, RunId, StageExecutionId},
    run::Run,
    stage::StageExecution,
};

pub(super) fn active_idea(id: IdeaId, title: &str, created_at: DateTime<Utc>) -> Idea {
    Idea {
        id,
        title: title.into(),
        created_at,
        ..crate::test_records::test_idea()
    }
}

pub(super) fn running_run(
    id: RunId,
    idea_id: IdeaId,
    workflow_id: &str,
    workflow_title: &str,
    started_at: DateTime<Utc>,
) -> Run {
    Run {
        id,
        workflow_id: workflow_id.into(),
        workflow_title: workflow_title.into(),
        artifact_root: "/tmp/art".into(),
        started_at,
        ..crate::test_records::test_run(idea_id)
    }
}

pub(super) fn running_stage(
    id: StageExecutionId,
    run_id: RunId,
    stage_id: &str,
    label: &str,
    started_at: DateTime<Utc>,
) -> StageExecution {
    StageExecution {
        id,
        stage_id: stage_id.into(),
        label: label.into(),
        started_at,
        ..crate::test_records::test_stage(run_id)
    }
}

pub(super) async fn seed_idea_and_run(
    pool: &sqlx::PgPool,
    title: &str,
    workflow_id: &str,
    workflow_title: &str,
) -> (IdeaId, RunId) {
    let (idea_id, run_id, now) = (IdeaId::new(), RunId::new(), Utc::now());
    db::repos::ideas::insert(pool, &active_idea(idea_id, title, now))
        .await
        .unwrap();
    db::repos::runs::insert(
        pool,
        &running_run(run_id, idea_id, workflow_id, workflow_title, now),
    )
    .await
    .unwrap();
    (idea_id, run_id)
}
