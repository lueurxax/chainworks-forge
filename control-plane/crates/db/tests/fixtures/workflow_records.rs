//! Frequently persisted test records. The caller owns identity and clock values.
#![allow(dead_code)]

use super::test_records;
use chrono::{DateTime, Utc};
use domain::{
    idea::{Idea, IdeaStatus},
    ids::{IdeaId, RunId, StageExecutionId},
    run::{Run, RunStatus},
    stage::{StageExecution, StageStatus},
};

pub(super) fn active_idea(id: IdeaId, title: &str, created_at: DateTime<Utc>) -> Idea {
    Idea {
        id,
        title: title.into(),
        body: "body".into(),
        status: IdeaStatus::Active,
        created_at,
        ..test_records::idea()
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
        idea_id,
        status: RunStatus::Running,
        workflow_id: workflow_id.into(),
        workflow_title: workflow_title.into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/art".into(),
        started_at,
        ..test_records::run()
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
        run_id,
        stage_id: stage_id.into(),
        label: label.into(),
        status: StageStatus::Running,
        iteration: 1,
        attempt_number: 1,
        started_at,
        ..test_records::stage_execution()
    }
}
