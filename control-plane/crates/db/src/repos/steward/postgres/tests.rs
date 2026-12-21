use crate::{repos::steward::*, session_store, writer};
use anyhow::{Context, Result};
use sqlx::{PgPool};
use std::{sync::Arc, time::Duration};
use tokio::task::JoinSet;

struct Fixture {
    _root: tempfile::TempDir,
    db: PgPool,
    pg: PgPool,
    file: String,
    id: String,
}

async fn postgres_pool() -> Result<PgPool> {
    Ok(crate::pg_fixture::server().await?)
}

async fn open(file: &str, pg: &PgPool) -> Result<PgPool> {
    let db = crate::pg_fixture::open(file).await?;
    writer::register_shared_writer(&db, Arc::new(writer::DbWriter::new(db.clone()))).await?;
    crate::pg_fixture::require_owner(&db, pg.clone()).await?;
    Ok(db)
}

impl Fixture {
    async fn new() -> Result<Self> {
        let pg = postgres_pool().await?;
        crate::review_storage::initialize_backend(&pg).await?;
        let root = tempfile::tempdir()?;
        let file = format!(
            "{}",
            root.path().join("steward.sqlite").display()
        );
        let db = open(&file, &pg).await?;
        let id = session_store::get(&db).context("missing store")?.id.clone();
        Ok(Self {
            _root: root,
            db,
            pg,
            file,
            id,
        })
    }

    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.db).await {
            writer.shutdown().await;
        }
        self.db.close().await;
    }

    async fn finish(self) -> Result<()> {
        self.stop().await;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(self.id)
            .execute(&self.pg)
            .await?;
        self.pg.close().await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn runtime_state_and_pending_changes_work_with_every_local_connection_held() -> Result<()> {
    let f = Fixture::new().await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        set_runtime_state(&f.db, "steward_config_hash", "first").await?;
        assert_eq!(
            get_runtime_state(&f.db, "steward_config_hash")
                .await?
                .as_deref(),
            Some("first")
        );
        assert_eq!(post_run_trigger_config(&f.db).await?, (false, 5));
        set_post_run_trigger_config(&f.db, true, 7).await?;
        assert_eq!(post_run_trigger_config(&f.db).await?, (true, 7));
        mark_config_change_pending(&f.db, Some("new"), None).await?;
        let change = take_config_change_pending(&f.db)
            .await?
            .context("missing change")?;
        assert_eq!(change.config_hash.as_deref(), Some("new"));
        assert_eq!(change.catalog_hash, None);
        assert_eq!(increment_completed_run_counter(&f.db).await?, 1);
        reset_completed_run_counter(&f.db).await?;
        assert_eq!(increment_completed_run_counter(&f.db).await?, 1);
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    drop(held);
    let local_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM steward_runtime_state")
        .fetch_one(&f.db)
        .await?;
    assert_eq!(local_count, 0);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn concurrent_completions_return_every_count_once() -> Result<()> {
    let f = Fixture::new().await?;
    let mut tasks = JoinSet::new();
    let mut results = Vec::new();
    const RUNS: usize = 20;
    for _ in 0..RUNS {
        let db = f.db.clone();
        tasks.spawn(async move { increment_completed_run_counter(&db).await });
    }
    while let Some(result) = tasks.join_next().await {
        results.push(result??);
    }
    results.sort_unstable();
    assert_eq!(results, (1..=RUNS).collect::<Vec<_>>());
    f.finish().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn restart_preserves_pending_hash_pair_for_exactly_one_consumer() -> Result<()> {
    let mut f = Fixture::new().await?;
    mark_config_change_pending(&f.db, Some("config"), Some("catalog")).await?;
    f.stop().await;
    f.db = open(&f.file, &f.pg).await?;
    let mut readers = JoinSet::new();
    for _ in 0..8 {
        let db = f.db.clone();
        readers.spawn(async move { take_config_change_pending(&db).await });
    }
    let mut taken = Vec::new();
    while let Some(result) = readers.join_next().await {
        taken.extend(result??);
    }
    assert_eq!(
        taken,
        vec![PendingConfigChange {
            config_hash: Some("config".into()),
            catalog_hash: Some("catalog".into())
        }]
    );
    mark_config_change_pending(&f.db, None, Some("later")).await?;
    let change = take_config_change_pending(&f.db)
        .await?
        .context("missing later change")?;
    assert_eq!(change.config_hash, None);
    assert_eq!(change.catalog_hash.as_deref(), Some("later"));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn outage_never_acknowledges_local_changes_and_restart_retains_prior_state() -> Result<()> {
    let mut f = Fixture::new().await?;
    mark_config_change_pending(&f.db, Some("previous"), None).await?;
    assert_eq!(increment_completed_run_counter(&f.db).await?, 1);
    crate::session_store::get(&f.db).context("fixture owner")?.pg.close().await;
    f.pg.close().await;
    assert!(get_runtime_state(&f.db, "config_change_pending")
        .await
        .is_err());
    assert!(set_runtime_state(&f.db, "config_change_pending", "0")
        .await
        .is_err());
    assert!(take_config_change_pending(&f.db).await.is_err());
    assert!(increment_completed_run_counter(&f.db).await.is_err());
    assert!(reset_completed_run_counter(&f.db).await.is_err());
    f.stop().await;
    f.pg = postgres_pool().await?;
    f.db = open(&f.file, &f.pg).await?;
    let change = take_config_change_pending(&f.db)
        .await?
        .context("lost prior change")?;
    assert_eq!(change.config_hash.as_deref(), Some("previous"));
    assert_eq!(increment_completed_run_counter(&f.db).await?, 2);
    f.finish().await
}
