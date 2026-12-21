//! Registered integration tests use only disposable PostgreSQL namespaces.
use anyhow::{Context, Result};
use db::{
    repos::{projections, work_items},
    session_store, writer,
};
use domain::ids::RunId;
use sqlx::PgPool;
use tempfile::TempDir;

const AT: &str = "2020-01-01T10:00:00+00:00";
struct Fixture {
    _root: TempDir,
    url: String,
    db: PgPool,
    pg: PgPool,
    run: RunId,
}

async fn queue(url: &str) -> Result<PgPool> {
    crate::pg_fixture::registered(url).await
}

impl Fixture {
    async fn seeded() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let url = root.path().join("queue").display().to_string();
        let db = queue(&url).await?;
        let pg = crate::pg_fixture::server().await?;
        let run = RunId::new();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES('idea','test','body',$1)")
            .bind(AT)
            .execute(&db)
            .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,current_state,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
           VALUES($1,'idea','running','prepare','test','test',$3,$4,$2)")
           .bind(run.to_string()).bind(AT)
           .bind(root.path().to_str().unwrap()).bind(root.path().join("output").to_str().unwrap())
           .execute(&db).await?;
        sqlx::query("INSERT INTO work_items(id,kind,status,payload_json,run_id,attempt_count,created_at,scheduled_at)
           VALUES('old','settle_stage','running','{}',$1,2,$2,$2),
                 ('active','settle_stage','running','{}',$1,3,$2,$2),
                 ('later','settle_stage','pending','{}',$1,0,$2,$2)")
           .bind(run.to_string()).bind(AT).execute(&db).await?;
        sqlx::query("UPDATE work_items SET status='completed',completed_at=$1 WHERE id='old'")
            .bind(AT)
            .execute(&db)
            .await?;
        projections::publish_run_progress(&db, run).await?;
        session_store::flush_execution(&db).await?;
        Ok(Self {
            _root: root,
            url,
            db,
            pg,
            run,
        })
    }
    async fn open(&self) -> Result<()> {
        crate::pg_fixture::require_owner(&self.db, self.pg.clone()).await
    }
    async fn migrated() -> Result<Self> {
        let f = Self::seeded().await?;
        f.open().await?;
        Ok(f)
    }
    async fn id(&self) -> Result<String> {
        Ok(
            sqlx::query_scalar("SELECT store_id FROM public.session_stores WHERE store_id=current_setting('chainworks.store_id')")
                .fetch_one(&self.db)
                .await?,
        )
    }
    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.db).await {
            writer.shutdown().await;
        }
        self.db.close().await;
    }
    async fn reopen(&mut self) -> Result<()> {
        self.stop().await;
        self.db = queue(&self.url).await?;
        self.open().await
    }
    async fn finish(self) -> Result<()> {
        self.stop().await;
        self.pg.close().await;
        Ok(())
    }
    async fn active(&self) -> Result<(String, Option<String>, i64)> {
        Ok(sqlx::query_as(
            "SELECT status,completed_at,(SELECT COUNT(*) FROM public.work_item_completions
                WHERE store_id=current_setting('chainworks.store_id') AND work_item_id='active')
                FROM work_items WHERE id='active'",
        )
        .fetch_one(&self.db)
        .await?)
    }
    async fn complete(&self, attempt: i64) -> Result<bool> {
        // Check the durable claim inside the same writer transaction whose
        // full prior row PostgreSQL compares before accepting the change.
        let mut tx = writer::begin_repository_transaction(&self.db, "work_items.complete").await?;
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM work_items
             WHERE id='active' AND kind='settle_stage' AND run_id=$1
               AND status='running' AND attempt_count=$2)",
        )
        .bind(self.run.to_string())
        .bind(attempt)
        .fetch_one(&mut **tx)
        .await?;
        if !current {
            tx.rollback().await?;
            return Ok(false);
        }
        work_items::complete_attempt_tx(&mut tx, "active", None, &Default::default()).await?;
        let reserved: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.work_item_completions c
             JOIN public.work_items w ON w.store_id=c.store_id AND w.id=c.work_item_id
             WHERE c.store_id=current_setting('chainworks.store_id') AND w.xmin=c.xmin
               AND c.work_item_id='active' AND c.kind='settle_stage' AND c.run_id=$1
               AND c.attempt_count=$2 AND w.status='completed' AND w.completed_at IS NULL)",
        )
        .bind(self.run.to_string())
        .bind(attempt)
        .fetch_one(&mut **tx)
        .await?;
        assert!(reserved);
        tx.commit().await?;
        session_store::flush_completions(&self.db).await?;
        Ok(true)
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn completed_rows_and_progress_survive_repeated_restart() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let id = f.id().await?;
    for _ in 0..2 {
        let old: (String, String, i64) = sqlx::query_as(
            "SELECT c.completed_at,p.current_state,p.revision
            FROM public.work_item_completions c JOIN public.run_progress p USING(store_id,run_id)
            WHERE c.store_id=$1 AND c.work_item_id='old' AND c.attempt_count=2",
        )
        .bind(&id)
        .fetch_one(&f.pg)
        .await?;
        assert_eq!(old, (AT.into(), "prepare".into(), 1));
        let local: Option<String> =
            sqlx::query_scalar("SELECT completed_at FROM work_items WHERE id='old'")
                .fetch_one(&f.db)
                .await?;
        assert!(local.is_none());
        assert!(
            sqlx::query("UPDATE work_items SET attempt_count=3 WHERE id='old'")
                .execute(&f.db)
                .await
                .is_err()
        );
        f.reopen().await?;
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn interrupting_completion_before_commit_preserves_the_claim_on_restart() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let mut tx = writer::begin_repository_transaction(&f.db, "work_items.complete").await?;
    work_items::complete_attempt_tx(&mut tx, "active", None, &Default::default()).await?;
    assert_eq!(f.active().await?, ("running".into(), None, 0));
    drop(tx);
    f.reopen().await?;
    assert_eq!(f.active().await?, ("running".into(), None, 0));
    assert!(f.complete(3).await?);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn only_the_current_claim_can_complete_and_retries_cannot_double_settle() -> Result<()> {
    let f = Fixture::migrated().await?;
    assert!(!f.complete(2).await?);
    let (a, b) = tokio::join!(f.complete(3), f.complete(3));
    assert_ne!(a?, b?);
    assert_eq!(f.active().await?, ("completed".into(), None, 1));
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM public.work_item_completions
         WHERE store_id=$1 AND work_item_id='active' AND attempt_count=3 AND completed_at IS NOT NULL")
        .bind(f.id().await?).fetch_one(&f.pg).await?;
    assert_eq!(count, 1);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rollback_discards_completion_and_leaves_the_claim_intact() -> Result<()> {
    let f = Fixture::migrated().await?;
    let mut tx = writer::begin_repository_transaction(&f.db, "work_items.complete").await?;
    work_items::complete_attempt_tx(&mut tx, "active", None, &Default::default()).await?;
    let reserved: i64 = sqlx::query_scalar(
        "SELECT attempt_count FROM public.work_item_completions WHERE store_id=current_setting('chainworks.store_id') AND work_item_id='active'",
    )
    .fetch_one(&mut **tx)
    .await?;
    assert_eq!(reserved, 3);
    tx.rollback().await?;
    session_store::flush_execution(&f.db).await?;
    assert_eq!(f.active().await?, ("running".into(), None, 0));
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.work_item_completions WHERE store_id=$1")
            .bind(f.id().await?)
            .fetch_one(&f.pg)
            .await?;
    assert_eq!(count, 1);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn offline_owner_before_reservation_requires_original_attempt_after_restart() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    db::review_storage::backend_for(&f.db)
        .await?
        .unwrap()
        .close()
        .await;
    assert!(f.complete(3).await.is_err());
    assert_eq!(f.active().await?, ("running".into(), None, 0));
    assert!(work_items::claim_next_non_invoke(&f.db).await.is_err());
    f.reopen().await?;
    assert_eq!(f.active().await?, ("running".into(), None, 0));
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.work_item_completions
        WHERE store_id=$1 AND work_item_id='active'",
    )
    .bind(f.id().await?)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(count, 0);
    assert!(!f.complete(2).await?);
    assert!(f.complete(3).await?);
    assert!(!f.complete(3).await?);
    assert_eq!(f.active().await?, ("completed".into(), None, 1));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn claim_waits_for_the_successor_receipt_and_replays_after_restart() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let mut tx = writer::begin_repository_transaction(&f.db, "work_items.complete").await?;
    work_items::complete_attempt_tx(&mut tx, "active", None, &Default::default()).await?;
    {
        let mut next = Box::pin(work_items::claim_next_non_invoke(&f.db));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut next)
                .await
                .is_err()
        );
        assert_eq!(f.active().await?, ("running".into(), None, 0));
    }
    tx.commit().await?;
    f.reopen().await?;
    assert_eq!(f.active().await?, ("completed".into(), None, 1));
    assert!(!f.complete(3).await?);
    assert_eq!(
        work_items::claim_next_non_invoke(&f.db).await?.unwrap().id,
        "later"
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn pending_completion_blocks_selected_invocation_before_claim_and_skips_it_before_limit(
) -> Result<()> {
    let f = Fixture::migrated().await?;
    sqlx::query("INSERT INTO work_items(id,kind,status,payload_json,run_id,attempt_count,created_at,scheduled_at)
         VALUES ('blocked','invoke_agent','pending',json_build_object('run_id',$1::text)::text,NULL,0,$2,$2),
                ('other','invoke_agent','pending','{}',NULL,0,$2,$2)")
        .bind(f.run.to_string()).bind(AT).execute(&f.db).await?;
    let first =
        work_items::select_pending_invoke_agents_for_start(&f.db, chrono::Utc::now(), 1).await?;
    assert_eq!(first[0].id, "blocked");
    let id = f.id().await?;
    sqlx::query("UPDATE public.work_items SET status='completion_pending' WHERE store_id=$1 AND id='active'")
        .bind(&id).execute(&f.pg).await?;
    let mut tx = f.db.begin().await?;
    assert!(work_items::completion_blocks_claim_tx(&mut tx, &first[0].id).await?);
    let failed = work_items::mark_claimed_running_tx(&mut tx, &first[0].id, chrono::Utc::now())
        .await
        .unwrap_err();
    assert!(format!("{failed:#}").contains("completion_receipt_pending"));
    tx.rollback().await?;
    let independent =
        work_items::select_pending_invoke_agents_for_start(&f.db, chrono::Utc::now(), 1).await?;
    assert_eq!(independent[0].id, "other");
    sqlx::query("UPDATE public.work_items SET status='running' WHERE store_id=$1 AND id='active'")
        .bind(&id)
        .execute(&f.pg)
        .await?;
    let resumed =
        work_items::select_pending_invoke_agents_for_start(&f.db, chrono::Utc::now(), 1).await?;
    assert_eq!(resumed[0].id, "blocked");
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn changed_attempt_or_missing_receipt_prevents_restart() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let id = f.id().await?;
    f.stop().await;
    sqlx::query("UPDATE public.work_items SET stage_id='wrong' WHERE store_id=$1 AND id='old'")
        .bind(&id)
        .execute(&f.pg)
        .await?;
    let error = queue(&f.url).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("completion_receipt_mismatch"),
        "{error:#}"
    );
    sqlx::query("UPDATE public.work_items SET stage_id=NULL WHERE store_id=$1 AND id='old'")
        .bind(&id)
        .execute(&f.pg)
        .await?;
    sqlx::query(
        "DELETE FROM public.work_item_completions WHERE store_id=$1 AND work_item_id='old'",
    )
    .bind(&id)
    .execute(&f.pg)
    .await?;
    let error = queue(&f.url).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("missing_completion_receipt"),
        "{error:#}"
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn replay_is_exact_and_changed_receipt_blocks_startup() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let id = f.id().await?;
    assert!(f.complete(3).await?);
    f.reopen().await?;
    assert!(!f.complete(3).await?);
    assert_eq!(f.active().await?, ("completed".into(), None, 1));
    f.stop().await;
    for set in [
        "completed_at='2001-01-01T10:00:00+00:00'",
        "attempt_count=2",
        "receipt_id='forged'",
    ] {
        let mut tx = f.pg.begin().await?;
        let prior:(String,String)=sqlx::query_as("SELECT completed_at,receipt_id FROM public.work_item_completions WHERE store_id=$1 AND work_item_id='active' FOR UPDATE")
            .bind(&id).fetch_one(&mut *tx).await?;
        sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE public.work_item_completions SET {set} WHERE store_id=$1 AND work_item_id='active'")))
            .bind(&id).execute(&mut *tx).await?;
        tx.commit().await?;
        let error = queue(&f.url).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("completion_receipt_mismatch"),
            "{error:#}"
        );
        sqlx::query("UPDATE public.work_item_completions SET completed_at=$2,receipt_id=$3,attempt_count=3 WHERE store_id=$1 AND work_item_id='active'")
            .bind(&id).bind(&prior.0).bind(&prior.1).execute(&f.pg).await?;
    }
    f.db = queue(&f.url).await?;
    assert_eq!(f.active().await?, ("completed".into(), None, 1));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn concurrent_progress_and_pending_restart_preserve_the_newest_revision() -> Result<()> {
    let mut f = Fixture::migrated().await?;
    let id = f.id().await?;
    sqlx::query("UPDATE runs SET current_state='review' WHERE id=$1")
        .bind(f.run.to_string())
        .execute(&f.db)
        .await?;
    let (a, b) = tokio::join!(
        projections::publish_run_progress(&f.db, f.run),
        projections::publish_run_progress(&f.db, f.run)
    );
    a?;
    b?;
    session_store::flush_execution(&f.db).await?;
    let sql =
        "SELECT revision,applied_revision,current_state FROM public.run_progress WHERE store_id=$1";
    let view: (i64, i64, String) = sqlx::query_as(sql).bind(&id).fetch_one(&f.pg).await?;
    assert_eq!(view, (3, 3, "review".into()));
    f.stop().await;
    sqlx::query("UPDATE public.run_progress SET revision=4 WHERE store_id=$1")
        .bind(&id)
        .execute(&f.pg)
        .await?;
    f.db = queue(&f.url).await?;
    f.open().await?;
    let view: (i64, i64, String) = sqlx::query_as(sql).bind(&id).fetch_one(&f.pg).await?;
    assert_eq!(view, (4, 4, "review".into()));
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn progress_handoff_includes_later_confirmed_revision_in_one_writer_commit() -> Result<()> {
    use tokio::time::{timeout, Duration};
    let f = Fixture::migrated().await?;
    let id = f.id().await?;
    let writer = writer::shared_writer_for(&f.db)
        .await
        .context("registered writer")?;
    let observe = crate::pg_fixture::WriteProbe::install(
        &f.db,
        "run_progress",
        "UPDATE",
        "NEW.applied_revision>OLD.applied_revision",
        "INSERT INTO @log@(entry) VALUES(NEW.run_id)",
    )
    .await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    projections::publish_run_progress(&f.db, f.run).await?;
    timeout(Duration::from_secs(2), async {
        while writer.heartbeat.snapshot().total_queued == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .context("ordinary handoff did not reach the writer")?;
    timeout(
        Duration::from_secs(1),
        projections::publish_run_progress(&f.db, f.run),
    )
    .await
    .context("later PostgreSQL publication waited on a queued writer")??;
    let progress = || {
        sqlx::query_as::<_, (i64, i64, String)>(
            "SELECT revision,applied_revision,current_state FROM public.run_progress
         WHERE store_id=$1 AND run_id=$2",
        )
        .bind(&id)
        .bind(f.run.to_string())
        .fetch_one(&f.pg)
    };
    assert_eq!(
        progress().await?,
        (3, 1, "prepare".into()),
        "no early acknowledgement"
    );
    drop(held);
    session_store::flush_execution(&f.db).await?;
    assert_eq!(
        progress().await?,
        (3, 3, "prepare".into()),
        "latest confirmed publication delivered"
    );
    assert_eq!(
        observe.entries().await?,
        vec![f.run.to_string()],
        "duplicate handoff task"
    );
    observe.remove().await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn progress_handoff_cannot_overwrite_an_unacknowledged_checkpoint() -> Result<()> {
    let mut f = Fixture::seeded().await?;
    sqlx::query("UPDATE runs SET workspace_root=$1, artifact_root=$2 WHERE id=$3")
        .bind(f._root.path().to_str().unwrap())
        .bind(f._root.path().join("checkpoint").to_str().unwrap())
        .bind(f.run.to_string())
        .execute(&f.db)
        .await?;
    f.open().await?;
    let id = f.id().await?;
    let trigger = crate::pg_fixture::WriteProbe::install(
        &f.db,
        "run_progress",
        "UPDATE",
        "NEW.applied_revision>OLD.applied_revision",
        "RAISE EXCEPTION 'checkpoint write unavailable'",
    )
    .await?;
    let transition = |status: &'static str| {
        sqlx::query("UPDATE runs SET status=$1 WHERE id=$2")
            .bind(status)
            .bind(f.run.to_string())
            .execute(&f.db)
    };
    transition("waiting_approval").await?;
    let failed = projections::publish_run_progress(&f.db, f.run)
        .await
        .unwrap_err();
    assert!(
        format!("{failed:#}").contains("checkpoint write unavailable"),
        "{failed:#}"
    );
    let held = transition("running").await.unwrap_err();
    assert!(
        format!("{held:#}").contains("progress_checkpoint_source_changed"),
        "{held:#}"
    );
    let pending = sqlx::query_as::<_, (i64, i64, String)>(
        "SELECT revision,applied_revision,run_status FROM public.run_progress
         WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&id)
    .bind(f.run.to_string())
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(
        pending,
        (2, 1, "waiting_approval".into()),
        "lost original checkpoint"
    );
    trigger.remove().await?;
    session_store::flush_execution(&f.db).await?;
    f.reopen().await?;
    let applied = sqlx::query_as::<_, (i64, i64, String)>(
        "SELECT revision,applied_revision,run_status FROM public.run_progress
         WHERE store_id=$1 AND run_id=$2",
    )
    .bind(&id)
    .bind(f.run.to_string())
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(
        applied,
        (2, 2, "waiting_approval".into()),
        "checkpoint must replay before new work"
    );
    f.finish().await
}

/// A stalled synchronous checkpoint must fence its own run and the drain,
/// without holding up progress for another coordinator.
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn blocked_checkpoint_does_not_hold_an_unrelated_advance() -> Result<()> {
    use tokio::time::{timeout, Duration};
    let f = Fixture::seeded().await?;
    let other = RunId::new();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES('other','other','body',$1)")
        .bind(AT)
        .execute(&f.db)
        .await?;
    sqlx::query(
        "INSERT INTO runs(id,idea_id,status,current_state,workflow_id,workflow_title,workspace_root,artifact_root,started_at)
         VALUES($1,'other','running','prepare','test','test',$2,$3,$4)",
    )
    .bind(other.to_string())
    .bind(f._root.path().to_str().unwrap())
    .bind(f._root.path().join("other").to_str().unwrap())
    .bind(AT)
    .execute(&f.db)
    .await?;
    sqlx::query("UPDATE runs SET workspace_root=$1, artifact_root=$2 WHERE id=$3")
        .bind(f._root.path().to_str().unwrap())
        .bind(f._root.path().join("first").to_str().unwrap())
        .bind(f.run.to_string())
        .execute(&f.db)
        .await?;
    projections::publish_run_progress(&f.db, other).await?;
    session_store::flush_execution(&f.db).await?;
    f.open().await?;
    let id = f.id().await?;
    // Wake the replay worker before the stalled publication. Its pending
    // drain must not turn a single row wait into a global publication fence.
    projections::publish_run_progress(&f.db, f.run).await?;
    sqlx::query("UPDATE runs SET status='waiting_approval',current_state='review'")
        .execute(&f.db)
        .await?;
    let mut blocker = f.pg.begin().await?;
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM public.run_progress WHERE store_id=$1 AND run_id=$2 FOR UPDATE",
    )
    .bind(&id)
    .bind(f.run.to_string())
    .fetch_one(&mut *blocker)
    .await?;

    let mut first = Box::pin(projections::publish_run_progress(&f.db, f.run));
    let exercise = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(&f.pg)
        .await?
        {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        let mut same = Box::pin(projections::publish_run_progress(&f.db, f.run));
        tokio::select! {
            result = &mut same => anyhow::bail!("same run passed its predecessor: {result:?}"),
            result = projections::publish_run_progress(&f.db, other) => result?,
        }
        let applied: (i64, i64) = sqlx::query_as(
            "SELECT revision,applied_revision FROM public.run_progress WHERE store_id=$1 AND run_id=$2",
        )
        .bind(&id)
        .bind(other.to_string())
        .fetch_one(&f.pg)
        .await?;
        assert_eq!(applied, (2, 2));
        Ok::<_, anyhow::Error>(())
    };
    let independent = tokio::select! {
        result = &mut first => anyhow::bail!("expected a blocked checkpoint: {result:?}"),
        result = timeout(Duration::from_secs(1), exercise) => result,
    };
    blocker.rollback().await?;
    first.await?;
    independent.context("unrelated advance blocked on another run's checkpoint")??;
    session_store::flush_execution(&f.db).await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn progress_reads_only_the_owner_and_rejects_a_divergent_guard() -> Result<()> {
    let f = Fixture::migrated().await?;
    let id = f.id().await?;
    let mut held = Vec::new();
    for _ in 0..f.db.options().get_max_connections() {
        held.push(f.db.acquire().await?);
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        projections::publish_run_progress(&f.db, f.run),
    )
    .await
    .context("running publication waited for a local connection")??;
    drop(held);
    session_store::flush_execution(&f.db).await?;
    let read = || {
        sqlx::query_as::<_, (i64, String)>(
            "SELECT revision,current_state FROM public.run_progress WHERE store_id=$1",
        )
        .bind(&id)
        .fetch_one(&f.pg)
    };
    assert_eq!(read().await?, (2, "prepare".into()));
    for (field, value) in [("current_state", "wrong"), ("id", "different-run")] {
        sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,ARRAY[$2::text],to_jsonb($3::text))
                     WHERE store_id=$1 AND relation='control_runs'")
            .bind(&id).bind(field).bind(value).execute(&f.pg).await?;
        let err = projections::publish_run_progress(&f.db, f.run)
            .await
            .unwrap_err();
        assert!(!err.is::<session_store::ProgressPublicationPending>());
        assert_eq!(read().await?, (2, "prepare".into()));
        sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,ARRAY[$2::text],to_jsonb($3::text))
                     WHERE store_id=$1 AND relation='control_runs'")
            .bind(&id).bind(field).bind(if field=="id" { f.run.to_string() } else { "prepare".to_owned() })
            .execute(&f.pg).await?;
    }
    f.finish().await
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../db/src/test_postgres.rs"
    ));
}
