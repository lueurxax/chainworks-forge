use chrono::Utc;
use db::repos::{ideas, runs};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{IdeaId, RunId};
use domain::run::Run;
use sqlx::SqlitePool;

pub(crate) fn make_idea(id: IdeaId) -> Idea {
    Idea {
        id,
        title: "Test idea".into(),
        body: "body".into(),
        workspace_root_path: None,
        project_key: None,
        status: IdeaStatus::Active,
        created_at: Utc::now(),
        archived_at: None,
    }
}

pub(crate) async fn seed_run(
    pool: &SqlitePool,
    make_run: impl FnOnce(RunId, IdeaId) -> Run,
) -> (IdeaId, RunId) {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(pool, &make_run(run_id, idea_id))
        .await
        .unwrap();
    (idea_id, run_id)
}
