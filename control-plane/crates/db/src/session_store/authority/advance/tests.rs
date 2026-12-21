use crate::{
    repos::work_items::{self, AdvanceAttemptFinish, NoninvokeClaimPrefix},
    session_store,
    work_item::{WorkItem, WorkItemKind, WorkItemStatus},
    writer::{self, owner::AdvanceClaims},
};
use anyhow::Result;
use chrono::Utc;
use domain::ids::RunId;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;

struct Fixture {
    _root: tempfile::TempDir,
    db: PgPool,
    pg: PgPool,
    id: String,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let pg = crate::pg_fixture::server().await?;
        crate::review_storage::verify_backend(&pg).await?;
        let root = tempfile::tempdir()?;
        let db =
            crate::pg_fixture::open(&format!("{}", root.path().join("control.sqlite").display()))
                .await?;
        writer::register_shared_writer(&db, Arc::new(writer::DbWriter::new(db.clone()))).await?;
        crate::pg_fixture::require_owner(&db, pg.clone()).await?;
        let id = session_store::get(&db).unwrap().id.clone();
        Ok(Self {
            _root: root,
            db,
            pg,
            id,
        })
    }
    async fn close(self) -> Result<()> {
        if let Some(writer) = writer::shared_writer_for(&self.db).await {
            writer.shutdown().await;
        }
        self.db.close().await;
        sqlx::query("DELETE FROM public.work_item_completions WHERE store_id=$1")
            .bind(&self.id)
            .execute(&self.pg)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.id)
            .execute(&self.pg)
            .await?;
        Ok(())
    }
}

fn task(run: RunId) -> WorkItem {
    let now = Utc::now();
    WorkItem {
        id: uuid::Uuid::new_v4().to_string(),
        kind: WorkItemKind::AdvanceRun,
        payload_json: serde_json::json!({"run_id":run}).to_string(),
        status: WorkItemStatus::Pending,
        run_id: Some(run),
        stage_id: None,
        created_at: now,
        scheduled_at: now,
        attempt_count: 0,
        last_error: None,
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn claim_waits_for_the_control_reply_and_never_dispatches_an_unknown_commit() -> Result<()> {
    for confirmed in [true, false] {
        let f = Fixture::new().await?;
        let item = task(RunId::new());
        work_items::enqueue(&f.db, &item).await?;
        let store = session_store::get(&f.db).unwrap();
        let writer = store.authority.write().await;
        store.authority.set_uncertain(true);
        // Same single-item claim as the sequential executor. A live writer
        // still owns the commit. Losing its reply must leave this row pending.
        let mut claim = Box::pin(work_items::claim_next_non_invoke(&f.db));
        let early = tokio::time::timeout(Duration::from_millis(75), &mut claim).await;
        if confirmed {
            store.authority.set_uncertain(false);
        }
        drop(writer);
        let (waited, result) = match early {
            Err(_) => (true, tokio::time::timeout(Duration::from_secs(2), claim).await?),
            Ok(result) => { drop(claim); (false, result) }
        };
        let row: (String, i64) = sqlx::query_as(
            "SELECT status,attempt_count FROM public.work_items WHERE store_id=$1 AND id=$2",
        ).bind(&f.id).bind(&item.id).fetch_one(&f.pg).await?;
        f.close().await?;
        assert!(waited, "claim returned before control reply: {result:?}");
        if confirmed {
            assert_eq!(result?.unwrap().id, item.id);
            assert_eq!(row, ("running".to_string(), 1));
        } else {
            assert_eq!(result.unwrap_err().to_string(), "publication_outcome_unknown");
            assert_eq!(row, ("pending".to_string(), 0));
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn dispatch_and_receipt_use_the_owner_with_command_pool_occupied() -> Result<()> {
    let f = Fixture::new().await?;
    let item = task(RunId::new());
    // Occupy the last command connection with a transaction.
    let mut readers = Vec::new();
    for _ in 1..f.db.options().get_max_connections() {
        readers.push(f.db.acquire().await?);
    }
    let lock = f.db.begin().await?;
    let claims = AdvanceClaims::default();
    tokio::time::timeout(Duration::from_secs(2), async {
        work_items::enqueue(&f.db, &item).await?;
        let NoninvokeClaimPrefix::Advance(mut items) =
            work_items::claim_noninvoke_prefix(&f.db, &claims, || false).await?
        else {
            anyhow::bail!("missing native claim");
        };
        assert_eq!(items.len(), 1);
        let (claimed, claim, permit) = items.remove(0).into_parts();
        assert_eq!(claimed.id, item.id);
        assert_eq!(claimed.attempt_count, 1);
        drop(permit);
        claim
            .owner
            .scope(async {
                assert!(
                    work_items::finish_advance_attempt(
                        &f.db,
                        &item.id,
                        1,
                        AdvanceAttemptFinish::Completed
                    )
                    .await?
                );
                assert!(
                    !work_items::finish_advance_attempt(
                        &f.db,
                        &item.id,
                        1,
                        AdvanceAttemptFinish::Completed
                    )
                    .await?
                );
                Ok::<_, anyhow::Error>(())
            })
            .await?;
        assert_eq!(
            work_items::find_by_id(&f.db, &item.id)
                .await?
                .unwrap()
                .status,
            WorkItemStatus::Completed
        );
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    lock.rollback().await?;
    drop(readers);
    let shared:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM work_items
        WHERE id=$1 AND kind='advance_run' AND status='completed' AND completed_at IS NULL)
        AND to_regclass('forge.work_completion_refs') IS NULL
        AND to_regclass('forge.work_completion_outbox') IS NULL")
        .bind(&item.id).fetch_one(&f.db).await?;
    assert!(shared);
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.work_items w JOIN public.work_item_completions c
        ON c.store_id=w.store_id AND c.work_item_id=w.id AND c.attempt_count=w.attempt_count
        WHERE w.store_id=$1 AND w.id=$2 AND w.status='completed'",
    )
    .bind(&f.id)
    .bind(&item.id)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(count, 1);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn concurrent_claimers_preserve_distinct_runs_cap_and_prefix() -> Result<()> {
    let f = Fixture::new().await?;
    let run = RunId::new();
    let first = task(run);
    let mut alias = task(RunId::new());
    alias.payload_json = first.payload_json.clone();
    for item in [&first, &alias] {
        work_items::enqueue(&f.db, item).await?;
    }
    for _ in 0..10 {
        work_items::enqueue(&f.db, &task(RunId::new())).await?;
    }
    let one = AdvanceClaims::default();
    let two = AdvanceClaims::default();
    let (a, b) = tokio::join!(
        work_items::claim_noninvoke_prefix(&f.db, &one, || false),
        work_items::claim_noninvoke_prefix(&f.db, &two, || false),
    );
    let (NoninvokeClaimPrefix::Advance(a), NoninvokeClaimPrefix::Advance(b)) = (a?, b?) else {
        anyhow::bail!("missing independent native coordinator prefixes");
    };
    assert_eq!((a.len(), b.len()), (4, 4));
    let owners: std::collections::HashSet<_> = a
        .into_iter()
        .chain(b)
        .map(|claimed| claimed.into_parts().0.id)
        .collect();
    assert_eq!(owners.len(), 8);
    assert!(owners.contains(&first.id));
    assert!(!owners.contains(&alias.id));
    assert!(work_items::claim_next_non_invoke(&f.db).await?.is_none());
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER(WHERE status='running' AND attempt_count=1),
                COUNT(*) FILTER(WHERE status='pending' AND attempt_count=0)
         FROM public.work_items WHERE store_id=$1",
    )
    .bind(&f.id)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(counts, (8, 4));
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn quarantine_rejects_claim_without_leaking_a_reservation() -> Result<()> {
    let f = Fixture::new().await?;
    let item = task(RunId::new());
    work_items::enqueue(&f.db, &item).await?;
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                 VALUES($1,'review_source_quarantine','q','{}')",
    )
    .bind(&f.id)
    .execute(&f.pg)
    .await?;
    let claims = AdvanceClaims::default();
    let result = work_items::claim_noninvoke_prefix(&f.db, &claims, || false).await;
    assert!(matches!(result,Err(ref err) if err.to_string().contains("advance_claim_denied")));
    assert!(claims.all().is_empty());
    let pending = work_items::find_by_id(&f.db, &item.id).await?.unwrap();
    assert_eq!(
        (pending.status, pending.attempt_count),
        (WorkItemStatus::Pending, 0)
    );
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn cold_capture_rejects_altered_or_missing_native_receipt() -> Result<()> {
    use crate::session_store::backup;
    let f = Fixture::new().await?;
    let item = task(RunId::new());
    work_items::enqueue(&f.db, &item).await?;
    let claimed = work_items::claim_next_non_invoke(&f.db).await?.unwrap();
    assert!(
        work_items::finish_advance_attempt(
            &f.db,
            &item.id,
            claimed.attempt_count,
            AdvanceAttemptFinish::Completed
        )
        .await?
    );
    let capture = || backup::fixture::capture(&f.pg, &f.id);
    let bytes = capture().await?;
    backup::fixture::verify(
        &f.pg,
        &f.id,
        &bytes,
        &crate::evidence_spool::sha256_hex(&bytes),
    )
    .await?;
    sqlx::query("UPDATE public.work_item_completions SET completed_at='2024-01-02T00:00:00Z' WHERE store_id=$1")
        .bind(&f.id).execute(&f.pg).await?;
    assert_eq!(
        capture().await.unwrap_err().to_string(),
        "invalid_advance_receipt"
    );
    sqlx::query("DELETE FROM public.work_item_completions WHERE store_id=$1")
        .bind(&f.id)
        .execute(&f.pg)
        .await?;
    assert_eq!(
        capture().await.unwrap_err().to_string(),
        "missing_advance_receipt"
    );
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn retry_commits_stage_cancellation_and_exact_replacement_together() -> Result<()> {
    let f = Fixture::new().await?;
    let run = RunId::new();
    let mut old = task(run);
    old.stage_id = Some("review".into());
    let mut replacement = task(run);
    replacement.stage_id = old.stage_id.clone();
    let mut other = task(run);
    other.stage_id = Some("next".into());
    for item in [&old, &other] {
        work_items::enqueue(&f.db, item).await?;
    }
    let mut tx = writer::begin_repository_transaction(&f.db, "command.RetryStage").await?;
    work_items::cancel_pending_or_running_by_stage_tx(
        &mut tx,
        run,
        "review",
        Utc::now(),
        "superseded_by_retry",
    )
    .await?;
    let mut linked = task(run);
    linked.kind = WorkItemKind::SettleStage;
    work_items::enqueue_tx(&mut tx, &linked).await?;
    work_items::enqueue_coupled(&mut tx, &replacement).await?;
    tx.commit().await?;
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id,status,xmin::text FROM public.work_items WHERE store_id=$1")
            .bind(&f.id)
            .fetch_all(&f.pg)
            .await?;
    let row = |id: &str| rows.iter().find(|r| r.0 == id).unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(row(&old.id).1, "cancelled");
    assert_eq!(row(&replacement.id).1, "pending");
    assert_eq!(row(&other.id).1, "pending");
    assert_eq!(row(&old.id).2, row(&replacement.id).2);
    assert_eq!(row(&linked.id).2, row(&replacement.id).2);
    let projected: Vec<(String, String)> = sqlx::query_as(
        "SELECT id,status FROM work_items WHERE kind='advance_run' ORDER BY id")
        .fetch_all(&f.db).await?;
    let mut expected = [&old.id, &replacement.id, &other.id].map(|id| {
        let v = row(id);
        (v.0.clone(), v.1.clone())
    });
    expected.sort();
    assert_eq!(projected, expected);
    f.close().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn settlement_timeout_reconciles_only_the_owned_attempt_without_redispatch() -> Result<()> {
    use crate::session_store::authority::advance_lifecycle::reconcile_completion;
    let f = Fixture::new().await?;
    let item = task(RunId::new());
    work_items::enqueue(&f.db, &item).await?;
    let claims = AdvanceClaims::default();
    let NoninvokeClaimPrefix::Advance(mut items) =
        work_items::claim_noninvoke_prefix(&f.db, &claims, || false).await?
    else { anyhow::bail!("missing native claim"); };
    let (claimed, claim, _permit) = items.remove(0).into_parts();
    let store = session_store::get(&f.db).unwrap();
    let mut blocker = f.pg.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,3))")
        .bind(&f.id).execute(&mut *blocker).await?;
    claim.owner.scope(async {
        let finish = work_items::finish_advance_attempt(
            &f.db, &claimed.id, claimed.attempt_count, AdvanceAttemptFinish::Completed);
        tokio::pin!(finish);
        let after_deadline = crate::review_storage::REMOTE_DEADLINE + Duration::from_millis(150);
        assert!(tokio::time::timeout(after_deadline, &mut finish).await.is_err());
        blocker.rollback().await?;
        assert!(finish.await?);
        // A second read after an ambiguous reply must verify the old receipt.
        assert!(!reconcile_completion(&f.db, &store, &item.id, 1).await?);
        assert!(reconcile_completion(&f.db, &store, &item.id, 2).await.is_err());
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.work_item_completions
             WHERE store_id=$1 AND work_item_id=$2 AND attempt_count=1")
            .bind(&f.id).bind(&item.id).fetch_one(&f.pg).await?;
        assert_eq!(count, 1);
        sqlx::query("UPDATE public.work_item_completions SET receipt_id='invalid'
                     WHERE store_id=$1 AND work_item_id=$2")
            .bind(&f.id).bind(&item.id).execute(&f.pg).await?;
        assert!(reconcile_completion(&f.db, &store, &item.id, 1).await.is_err());
        Ok::<_, anyhow::Error>(())
    }).await?;
    assert!(reconcile_completion(&f.db, &store, &item.id, 1).await.is_err());
    f.close().await
}
