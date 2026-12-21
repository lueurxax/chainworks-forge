use super::*;
use crate::{
    pool,
    repos::work_items,
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
};
use anyhow::Result;
use std::{sync::Arc, time::Duration};

async fn setup() -> Result<PgPool> {
    let pool = crate::pg_fixture::open("").await?;
    crate::writer::register_shared_writer(
        &pool,
        Arc::new(crate::writer::DbWriter::new(pool.clone())),
    )
    .await?;
    Ok(pool)
}

async fn list_complete(pool: &PgPool) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT complete FROM review_storage_list_normalization_cursor WHERE singleton=1",
    )
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
async fn maintenance_drains_both_cursors_and_retains_malformed_originals() -> Result<()> {
    let pool = setup().await?;
    let original = r#"{"p113_reviewer_assignment":{"damaged":true}}"#;
    for _ in 0..3 {
        let item = WorkItem {
            id: uuid::Uuid::new_v4().to_string(),
            kind: WorkItemKind::InvokeAgent,
            payload_json: original.to_owned(),
            status: WorkItemStatus::Pending,
            run_id: None,
            stage_id: None,
            created_at: chrono::Utc::now(),
            scheduled_at: chrono::Utc::now(),
            attempt_count: 0,
            last_error: None,
        };
        work_items::enqueue(&pool, &item).await?;
    }
    let (_stop, rx) = watch::channel(false);
    tokio::time::timeout(Duration::from_secs(8), run_worker(pool.clone(), rx)).await?;
    assert!(list_complete(&pool).await?);
    let (unchanged, held): (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM work_items WHERE payload_json=$1), (SELECT count(*) FROM review_assignment_normalization_issues)").bind(original).fetch_one(&pool).await?;
    assert_eq!((unchanged, held), (3, 3));
    let remaining: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM work_items WHERE rowid>(SELECT last_rowid FROM review_assignment_normalization_state WHERE singleton=1))").fetch_one(&pool).await?;
    assert!(
        !remaining,
        "retained malformed data must not prevent cursor convergence"
    );
    Ok(())
}

#[tokio::test]
async fn maintenance_honors_shutdown_before_first_write() -> Result<()> {
    let pool = setup().await?;
    let (_stop, rx) = watch::channel(true);
    tokio::time::timeout(Duration::from_secs(1), run_worker(pool.clone(), rx)).await?;
    assert!(!list_complete(&pool).await?);
    Ok(())
}

#[tokio::test]
async fn maintenance_never_advances_quarantined_history() -> Result<()> {
    let pool = setup().await?;
    let idea = domain::ids::IdeaId::new();
    let run = domain::ids::RunId::new();
    sqlx::query(
        "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'maintenance','synthetic','now')",
    )
    .bind(idea.to_string())
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'maintenance','maintenance','unused','unused','now')").bind(run.to_string()).bind(idea.to_string()).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO review_source_quarantine VALUES($1,'unconfined_provider_source_conflict')",
    )
    .bind(run.to_string())
    .execute(&pool)
    .await?;
    let (_stop, rx) = watch::channel(false);
    tokio::time::timeout(Duration::from_secs(1), run_worker(pool.clone(), rx)).await?;
    assert!(!list_complete(&pool).await?);
    let assignment_cursor: i64 = sqlx::query_scalar(
        "SELECT last_rowid FROM review_assignment_normalization_state WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(assignment_cursor, 0);
    Ok(())
}
