use crate::{repos::work_items, session_store, work_item::WorkItem, writer};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{PgPool};
use std::{sync::Arc, time::Duration};

const NOW: &str = "2026-12-11T13:41:56.500000000Z";
const RUN: &str = "36e9f9b5-c6bd-4e8a-a5ed-7773b205fb02";

struct Fixture {
    _root: tempfile::TempDir,
    file: String,
    db: PgPool,
    pg: PgPool,
    store: String,
    control: Vec<WorkItem>,
}

async fn local(file: &str) -> Result<PgPool> {
    let db = crate::pg_fixture::registered(file).await?;
    Ok(db)
}

async fn remote() -> Result<PgPool> {
    Ok(crate::pg_fixture::server().await?)
}

async fn select(db: &PgPool, limit: i64) -> Result<Vec<WorkItem>> {
    work_items::select_pending_invoke_agents_for_start(db, NOW.parse::<DateTime<Utc>>()?, limit)
        .await
}

impl Fixture {
    async fn new() -> Result<Self> {
        let pg = remote().await?;
        crate::review_storage::verify_backend(&pg).await?;
        let root = tempfile::tempdir()?;
        let file = format!(
            "{}",
            root.path().join("invoke.sqlite").display()
        );
        let db = local(&file).await?;
        crate::session_store::authority::bind_scheduler_run(&mut *db.acquire().await?,RUN).await?;
        sqlx::query(
            r#"INSERT INTO work_items(id,kind,status,run_id,stage_id,payload_json,attempt_count,
                                       last_error,created_at,scheduled_at) VALUES
               ('z-first','invoke_agent','pending',$1,'review','{ "provider" : "codex" }',
                2,'retry','2026-12-11T13:40:00.123456789+00:00',$2),
               ('a-second','invoke_agent','pending',NULL,NULL,'{}',0,NULL,$2,$2),
               ('future','invoke_agent','pending',NULL,NULL,'{}',0,NULL,$2,
                '2026-12-11T13:41:56.500000001+00:00')"#,
        )
        .bind(RUN)
        .bind(NOW)
        .execute(&db)
        .await?;
        let control = select(&db, -1).await?;
        assert_eq!(ids(&control), ["z-first", "a-second"]);
        crate::pg_fixture::require_owner(&db, pg.clone()).await?;
        let store = session_store::get(&db)
            .context("missing queue owner")?
            .id
            .clone();
        Ok(Self {
            _root: root,
            file,
            db,
            pg,
            store,
            control,
        })
    }

    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.db).await {
            writer.shutdown().await;
        }
        self.db.close().await;
    }

    async fn close(self) -> Result<()> {
        self.stop().await;
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.store).execute(&self.pg).await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(self.store)
            .execute(&self.pg)
            .await?;
        self.pg.close().await;
        Ok(())
    }
}

fn ids(items: &[WorkItem]) -> Vec<&str> {
    items.iter().map(|item| item.id.as_str()).collect()
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn invokes_read_only_owner_with_exact_due_time_fifo_and_original_payload() -> Result<()> {
    let f = Fixture::new().await?;
    sqlx::query(
        "INSERT INTO public.work_items(store_id,queue_rowid,id,kind,status,payload_json,
                                       created_at,scheduled_at,attempt_count)
         SELECT $1,100+i,'invalid-'||i,'invoke_agent','pending','{}',
                CASE WHEN i=65 THEN '!invalid' ELSE $2 END,
                CASE WHEN i=65 THEN $2 ELSE '!invalid' END,0
         FROM generate_series(1,65) AS n(i)",
    )
    .bind(&f.store)
    .bind(NOW)
    .execute(&f.pg)
    .await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    let current = tokio::time::timeout(Duration::from_secs(5), async {
        assert_eq!(ids(&select(&f.db, 1).await?), ["z-first"]);
        assert!(select(&f.db, 0).await?.is_empty());
        assert_eq!(
            serde_json::to_value(select(&f.db, -1).await?)?,
            serde_json::to_value(&f.control)?
        );
        let payload = r#"{ "provider": "claude", "session_reuse_scope": null }"#;
        sqlx::query(
            "UPDATE public.work_items SET payload_json=$2 WHERE store_id=$1 AND id='z-first'",
        )
        .bind(&f.store)
        .bind(payload)
        .execute(&f.pg)
        .await?;
        let current = select(&f.db, 1).await?;
        assert_eq!(current[0].payload_json, payload);
        Ok::<_, anyhow::Error>(current)
    })
    .await
    .context("invoke poll needed an available local connection")??;
    drop(held);
    let mut tx = f.db.begin().await?;
    // The previously observed payload is stale. The authoritative row is
    // now shared by the reader and the writer, including its exact bytes.
    assert!(!work_items::claim_invoke_unless_held_tx(&mut tx, &f.control[0], None, NOW).await?);
    assert!(work_items::claim_invoke_unless_held_tx(&mut tx, &current[0], None, NOW).await?);
    tx.rollback().await?;
    f.close().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn invokes_apply_all_completion_scopes_before_limit_without_parsing_invalid_json(
) -> Result<()> {
    let f = Fixture::new().await?;
    sqlx::query(
        r#"INSERT INTO public.work_items(store_id,queue_rowid,id,kind,status,payload_json,
                                         created_at,scheduled_at,attempt_count)
           VALUES ($1,10,'previous','invoke_agent','completion_pending',
                   '{"run_id":"36e9f9b5-c6bd-4e8a-a5ed-7773b205fb02","run_id":"alternate"}',$2,$2,1),
                  ($1,11,'advance-after-invoke:previous','invoke_agent','pending','{}',$2,$2,0),
                  ($1,12,'by-payload','invoke_agent','pending',
                   '{"run_id":"alternate","run_id":"another"}',$2,$2,0),
                  ($1,13,'unrelated','invoke_agent','pending','broken',$2,$2,0)"#,
    )
    .bind(&f.store)
    .bind(NOW)
    .execute(&f.pg)
    .await?;
    assert_eq!(ids(&select(&f.db, 2).await?), ["a-second", "unrelated"]);
    sqlx::query(
        "UPDATE public.work_items SET kind='startup_repair' WHERE store_id=$1 AND id='previous'",
    )
    .bind(&f.store)
    .execute(&f.pg)
    .await?;
    assert!(select(&f.db, -1).await?.is_empty());
    f.close().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn invokes_fail_closed_during_owner_loss_and_reopen_from_same_queue() -> Result<()> {
    let mut f = Fixture::new().await?;
    let now = Utc::now();
    let mut steward = f.control[0].clone();
    steward.kind = crate::work_item::WorkItemKind::StewardAnalysis;
    steward.id = "abandoned-steward".to_owned();
    steward.payload_json = r#"{"reason":"config_change"}"#.to_owned();
    steward.run_id = None;
    steward.stage_id = None;
    steward.status = crate::work_item::WorkItemStatus::Running;
    work_items::enqueue(&f.db, &steward).await?;
    assert_eq!(
        work_items::requeue_running_steward_analysis_on_startup(&f.db, now, "restart").await?, 1
    );
    assert_eq!(
        work_items::requeue_running_steward_analysis_on_startup(&f.db, now, "restart").await?, 0
    );
    let row: (String, i64, String) = sqlx::query_as(
        "SELECT status,attempt_count,last_error FROM public.work_items WHERE store_id=$1 AND id=$2"
    ).bind(&f.store).bind(&steward.id).fetch_one(&f.pg).await?;
    assert_eq!(row, ("pending".into(), steward.attempt_count + 1, "restart".into()));
    crate::session_store::get(&f.db).unwrap().pg.close().await;
    assert!(select(&f.db, 1).await.is_err());
    assert!(work_items::requeue_running_steward_analysis_on_startup(&f.db, now, "restart")
        .await.is_err());
    assert!(work_items::fail_running_invoke_agents_with_terminal_failed_outputs_on_startup(
        &f.db, "restart"
    ).await.is_err());
    assert!(work_items::requeue_running_invoke_agent_on_startup(&f.db, now, "restart")
        .await.is_err());
    f.stop().await;
    f.pg = remote().await?;
    assert!(select(&f.db, 1).await.is_err());
    f.db = local(&f.file).await?;
    crate::pg_fixture::require_owner(&f.db, f.pg.clone()).await?;
    assert_eq!(
        session_store::get(&f.db).context("missing queue owner")?.id,
        f.store
    );
    assert_eq!(
        serde_json::to_value(select(&f.db, -1).await?)?,
        serde_json::to_value(&f.control)?
    );
    f.close().await
}
