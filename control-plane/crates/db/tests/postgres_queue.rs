//! PostgreSQL queue authority against a disposable store and fresh projection.
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use db::{repos::work_items, session_store, writer};
use sqlx::{PgPool};
use std::sync::Arc;

const AT: &str = "2020-01-01T10:00:00Z";
const NOW: &str = "2020-01-01T10:00:00.000000001Z";
const FUTURE: &str = "2020-01-01T10:00:00.000000002Z";

async fn exercise(db: &PgPool, pg: &PgPool, id: &str) -> Result<()> {
    let now = NOW.parse::<DateTime<Utc>>()?;
    let selected = work_items::select_pending_invoke_agents_for_start(db, now, 1).await?;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, "blocked");
    // Make the hold visible solely in the authority. A local poll or a PG
    // existence check followed by local admission would pick the blocked row.
    let changed = sqlx::query(
        "UPDATE public.work_items SET status='completion_pending'
            WHERE store_id=$1 AND id='predecessor' AND status='running'",
    )
    .bind(id)
    .execute(pg)
    .await?
    .rows_affected();
    assert_eq!(changed, 1);
    let next = work_items::select_pending_invoke_agents_for_start(db, now, 1).await?;
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].id, "z-first");
    let coordinator = work_items::claim_next_non_invoke(db)
        .await?
        .context("missing other run")?;
    assert_eq!(coordinator.id, "unrelated");
    assert_eq!(coordinator.attempt_count, 1);
    let remote: (String, i64) = sqlx::query_as(
        "SELECT status,attempt_count FROM public.work_items WHERE store_id=$1 AND id='unrelated'",
    )
    .bind(id)
    .fetch_one(pg)
    .await?;
    assert_eq!(remote, ("running".to_string(), 1));
    let changed = sqlx::query(
        "UPDATE public.work_items SET status='running'
            WHERE store_id=$1 AND id='predecessor' AND status='completion_pending'",
    )
    .bind(id)
    .execute(pg)
    .await?
    .rows_affected();
    assert_eq!(changed, 1);
    let resumed = work_items::select_pending_invoke_agents_for_start(db, now, 3).await?;
    assert_eq!(
        resumed.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(),
        ["blocked", "z-first", "a-second"]
    );

    // A changed invocation cannot be started from a stale preclaim.
    assert!(
        work_items::apply_invoke_quota_fallback(db, &next[0], r#"{"provider":"updated"}"#).await?
    );
    let mut tx = db.begin().await?;
    assert!(!work_items::claim_invoke_unless_held_tx(&mut tx, &next[0], None, AT).await?);
    // The pinned repository transaction now reads the same PostgreSQL
    // rows. It must see the new payload and never start the stale one.
    let current = work_items::select_pending_invoke_agents_for_start_tx(&mut tx, now, 2).await?;
    assert_eq!(current[1].id, next[0].id);
    assert_eq!(current[1].payload_json, r#"{"provider":"updated"}"#);
    tx.rollback().await?;
    // A detached transaction has no dispatch authority, even when it
    // can connect to this exact disposable database.
    let mut detached = pg.begin().await?;
    assert!(work_items::select_pending_invoke_agents_for_start_tx(&mut detached, now, 1)
        .await.is_err());
    detached.rollback().await?;
    let fresh = work_items::select_pending_invoke_agents_for_start(db, now, 2).await?;
    assert_eq!(fresh[1].payload_json, r#"{"provider":"updated"}"#);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_holds_filter_both_lanes_before_fifo_limit_and_reject_stale_invokes() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let url = format!(
        "{}",
        root.path().join("queue").display()
    );
    let db = crate::pg_fixture::open(&url).await?;
    writer::register_shared_writer(&db, Arc::new(writer::DbWriter::new(db.clone()))).await?;
    let pg = crate::pg_fixture::server().await?;
    // More than one metadata page of bad timestamps must not consume the limit.
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<65)
       INSERT INTO work_items(id,kind,status,payload_json,attempt_count,created_at,scheduled_at)
       SELECT 'bad-'||i,'invoke_agent','pending','{}',0,$1,'!invalid' FROM n",
    )
    .bind(AT)
    .execute(&db)
    .await?;
    let run = domain::ids::RunId::new().to_string();
    sqlx::query(
        "INSERT INTO work_items(id,kind,status,payload_json,attempt_count,created_at,scheduled_at)
         VALUES ('predecessor','invoke_agent','running',json_build_object('run_id',$1::text)::text,1,$2,$2),
                ('blocked','invoke_agent','pending',json_build_object('run_id',$1::text)::text,0,$2,$2),
                ('z-first','invoke_agent','pending','{}',0,$2,$2),
                ('a-second','invoke_agent','pending','{}',0,$2,$2),
                ('future','invoke_agent','pending','{}',0,$2,$3),
                ('advance-after-invoke:predecessor','advance_run','pending','{}',0,$2,$2)",
    )
    .bind(run)
    .bind(AT)
    .bind(FUTURE)
    .execute(&db)
    .await?;
    crate::pg_fixture::require_owner(&db, pg.clone()).await?;
    let id: String = sqlx::query_scalar("SELECT store_id FROM public.session_stores WHERE store_id=current_setting('chainworks.store_id')")
        .fetch_one(&db)
        .await?;
    let at = AT.parse()?;
    let transferred: i64 = sqlx::query_scalar(
        "SELECT queue_rowid FROM public.work_items WHERE store_id=$1
            AND id='advance-after-invoke:predecessor' AND status='pending' AND attempt_count=0",
    )
    .bind(&id)
    .fetch_one(&pg)
    .await?;
    assert!(transferred >= 1_i64 << 62);
    {
        let key = "unrelated";
        work_items::enqueue(
            &db,
            &db::work_item::WorkItem {
                id: key.to_owned(),
                kind: db::work_item::WorkItemKind::AdvanceRun,
                payload_json: "{}".into(),
                status: db::work_item::WorkItemStatus::Pending,
                run_id: None,
                stage_id: None,
                created_at: at,
                scheduled_at: at,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await?;
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE kind='advance_run'")
        .fetch_one(&db)
        .await?;
    assert_eq!(count, 2);
    let result = exercise(&db, &pg, &id).await;
    if let Some(writer) = writer::shared_writer_for(&db).await {
        writer.shutdown().await;
    }
    db.close().await;
    sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
        .bind(&id)
        .execute(&pg)
        .await?;
    pg.close().await;
    result
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
