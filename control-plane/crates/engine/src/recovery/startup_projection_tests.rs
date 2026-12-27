#![cfg(test)]

use super::*;
use std::future::{poll_fn, Future};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use tokio::sync::{Notify, Semaphore};

struct Fixture {
    root: tempfile::TempDir,
    pool: PgPool,
    writer: Arc<DbWriter>,
    service: RecoveryService,
    run: domain::ids::RunId,
    armed: Arc<AtomicBool>,
    entered: Arc<Notify>,
    release: Arc<Semaphore>,
}

impl Fixture {
    async fn new() -> Result<Self> {
        Self::with_slots(1).await
    }

    async fn with_slots(slots: u32) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let armed = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let (a, e, r) = (armed.clone(), entered.clone(), release.clone());
        let pool = crate::pg_fixture::configured("", slots, |options| {
            options.min_connections(slots).before_acquire(move |_, _| {
                let (armed, entered, release) = (a.clone(), e.clone(), r.clone());
                Box::pin(async move {
                    if armed.swap(false, Ordering::SeqCst) {
                        // This callback belongs to the actual SQLx checkout in
                        // the real dedicated projection worker, before its SQL.
                        entered.notify_one();
                        release.acquire().await.expect("test gate closed").forget();
                    }
                    Ok(true)
                })
            })
        })
        .await?;
        let writer = Arc::new(DbWriter::new(pool.clone()));
        db::writer::register_shared_writer(&pool, writer.clone()).await?;
        let idea = domain::ids::IdeaId::new();
        let run = domain::ids::RunId::new();
        let now = Utc::now().to_rfc3339();
        let mut tx =
            db::writer::begin_repository_transaction(&pool, "test.startup_projection.fixture")
                .await?;
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Projection lifecycle','Actual startup job',$2)")
            .bind(idea.to_string()).bind(&now).execute(&mut **tx).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES ($1,$2,'running','projection','Projection lifecycle',$3,$4,$5)")
            .bind(run.to_string()).bind(idea.to_string()).bind(root.path().to_str().unwrap())
            .bind(root.path().join("artifacts").to_str().unwrap()).bind(&now).execute(&mut **tx).await?;
        tx.commit().await?;
        let service = RecoveryService::new_with_db_writer(
            pool.clone(),
            WorkQueue::new(pool.clone()),
            crate::event_bus::new_bus(16),
            writer.clone(),
        );
        Ok(Self {
            root,
            pool,
            writer,
            service,
            run,
            armed,
            entered,
            release,
        })
    }

    async fn start_blocked(&self) -> Result<()> {
        self.start_blocked_for(&self.service).await
    }

    async fn start_blocked_for(&self, service: &RecoveryService) -> Result<()> {
        let entered = self.entered.notified();
        tokio::pin!(entered);
        entered.as_mut().enable();
        self.armed.store(true, Ordering::SeqCst);
        service.spawn_startup_read_projection(self.run).await?;
        tokio::time::timeout(Duration::from_secs(10), entered)
            .await
            .context("actual projection checkout did not reach its physical gate")?;
        Ok(())
    }

    async fn finish(self) -> Result<()> {
        // Always release the actual SQLx checkout before joining or tearing down.
        self.release.add_permits(1);
        let drained = self.service.drain_startup_read_projections().await;
        let summary: Result<Option<String>, sqlx::Error> =
            sqlx::query_scalar("SELECT run_id FROM run_summaries WHERE run_id=$1")
                .bind(self.run.to_string())
                .fetch_optional(&self.pool)
                .await;
        self.writer.shutdown().await;
        self.pool.close().await;
        drop(self.root);
        drained?;
        anyhow::ensure!(
            summary? == Some(self.run.to_string()),
            "real projection did not publish its run summary"
        );
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn startup_projection_lifecycle_keeps_readiness_async_and_joins_real_worker() {
    let fixture = Fixture::new().await.unwrap();
    let observed = async {
        fixture.start_blocked().await?;
        let handles = fixture
            .service
            .work_queue
            .startup_projection_jobs()
            .lock()
            .await
            .handles
            .len();
        let mut drain = Box::pin(fixture.service.drain_startup_read_projections());
        let initial = poll_fn(|cx| Poll::Ready(drain.as_mut().poll(cx))).await;
        let pending = initial.is_pending();
        fixture.release.add_permits(1);
        match initial {
            Poll::Pending => drain.await?,
            Poll::Ready(result) => result?,
        }
        let remaining = fixture
            .service
            .work_queue
            .startup_projection_jobs()
            .lock()
            .await
            .handles
            .len();
        Ok::<_, anyhow::Error>((handles, pending, remaining))
    }
    .await;
    let finished = fixture.finish().await;
    finished.expect("actual projection/writer/pool did not physically finish");
    let (handles, pending, remaining) = observed.unwrap();
    assert_eq!(
        handles, 1,
        "readiness failed to retain the actual spawned job"
    );
    assert_eq!(remaining, 0, "normal drain did not join the actual worker");
    assert!(
        pending,
        "drain claimed completion while the actual SQLx checkout was blocked"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn startup_projection_lifecycle_cancelled_drain_retains_real_handle_for_resume() {
    let fixture = Fixture::new().await.unwrap();
    let observed = async {
        fixture.start_blocked().await?;
        let mut drain = Box::pin(fixture.service.drain_startup_read_projections());
        let pending = poll_fn(|cx| Poll::Ready(drain.as_mut().poll(cx).is_pending())).await;
        drop(drain); // Cancellation drops the waiter, never the stored JoinHandle.
        let retained = fixture
            .service
            .work_queue
            .startup_projection_jobs()
            .lock()
            .await
            .handles
            .len();
        fixture.release.add_permits(1);
        fixture.service.drain_startup_read_projections().await?;
        let remaining = fixture
            .service
            .work_queue
            .startup_projection_jobs()
            .lock()
            .await
            .handles
            .len();
        Ok::<_, anyhow::Error>((pending, retained, remaining))
    }
    .await;
    let finished = fixture.finish().await;
    finished.expect("resumed actual projection/writer/pool did not physically finish");
    let (pending, retained, remaining) = observed.unwrap();
    assert!(
        pending,
        "physical projection unexpectedly bypassed its checkout gate"
    );
    assert_eq!(retained, 1, "cancelled drain detached the actual job");
    assert_eq!(remaining, 0, "resumed drain did not join the actual worker");
}

#[tokio::test(flavor = "current_thread")]
async fn startup_projection_lifecycle_shared_queue_survives_local_drop_and_closes_admission() {
    let fixture = Fixture::new().await.unwrap();
    let observed = async {
        let local = RecoveryService::new_with_db_writer(
            fixture.pool.clone(),
            fixture.service.work_queue.clone(),
            crate::event_bus::new_bus(16),
            fixture.writer.clone(),
        );
        fixture.start_blocked_for(&local).await?;
        // The actual job is retained by the common WorkQueue family, not by
        // this temporary recovery service (as in the StartupRepair executor).
        drop(local);
        let mut shutdown = Box::pin(fixture.service.shutdown_startup_read_projections());
        let pending = poll_fn(|cx| Poll::Ready(shutdown.as_mut().poll(cx).is_pending())).await;
        drop(shutdown); // Keep the real handle and closed-admission fence on cancellation.
        let (closed, retained) = {
            let state = fixture
                .service
                .work_queue
                .startup_projection_jobs()
                .lock()
                .await;
            let closed = *state.closed.borrow();
            (closed, state.handles.len())
        };
        let late = fixture
            .service
            .spawn_startup_read_projection(fixture.run)
            .await;
        fixture.release.add_permits(1);
        fixture.service.shutdown_startup_read_projections().await?;
        let remaining = fixture
            .service
            .work_queue
            .startup_projection_jobs()
            .lock()
            .await
            .handles
            .len();
        Ok::<_, anyhow::Error>((pending, closed, retained, late, remaining))
    }
    .await;
    let finished = fixture.finish().await;
    finished.expect("shared actual projection/writer/pool did not physically finish");
    let (pending, closed, retained, late, remaining) = observed.unwrap();
    assert!(
        pending,
        "shared owner lost the local service's blocked physical job"
    );
    assert!(closed, "cancelled shutdown reopened projection admission");
    assert_eq!(retained, 1, "local recovery drop detached the actual job");
    let error = late.expect_err("closed projection family accepted a late actual registration");
    assert_eq!(error.to_string(), "startup projection admission is closed");
    assert_eq!(
        remaining, 0,
        "sibling recovery failed to join the shared actual job"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn startup_projection_lifecycle_keeps_one_rebuild_in_the_writer_queue() -> Result<()> {
    // A second checkout is physically available. No queueing deadline should
    // be spent waiting for a different run's six projection submissions.
    let fixture = Fixture::with_slots(2).await?;
    fixture.start_blocked().await?;
    let entered = fixture.entered.clone();
    let next = entered.notified();
    tokio::pin!(next);
    next.as_mut().enable();
    fixture.armed.store(true, Ordering::SeqCst);
    fixture
        .service
        .spawn_startup_read_projection(fixture.run)
        .await?;
    let overlap = tokio::time::timeout(Duration::from_millis(300), &mut next)
        .await
        .is_ok();
    fixture.release.add_permits(2);
    if !overlap {
        tokio::time::timeout(Duration::from_secs(10), &mut next).await?;
    }
    fixture.finish().await?;
    anyhow::ensure!(!overlap, "two startup rebuilds competed for the writer");
    Ok(())
}

/// Canonical writes outrank projections. A backlog of short ones outlasts the
/// projections' one-second queue budget although each releases the publication
/// guard in between. No projection SQL runs meanwhile, so nothing is damaged.
async fn canonical_backlog(
    fixture: &Fixture,
) -> Result<tokio::task::JoinSet<db::write_class::WriteResult>> {
    let entered = Arc::new(Notify::new());
    let mut backlog = tokio::task::JoinSet::new();
    for turn in 0..40 {
        let (writer, entered) = (fixture.writer.clone(), entered.clone());
        backlog.spawn(async move {
            let mut op = class_a_operation(
                "test.startup_projection.canonical_write",
                WriteLane::CriticalBarrier,
                format!("canonical-write-{turn}"),
            );
            op.deadline = Duration::from_secs(20);
            op.deadline_reason = Some("startup projection queue test");
            writer
                .submit(op, move |_pool| async move {
                    entered.notify_one();
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    Ok(1)
                })
                .await
        });
    }
    tokio::time::timeout(Duration::from_secs(10), entered.notified()).await?;
    Ok(backlog)
}

async fn summary_cursor_is_frozen(fixture: &Fixture) -> Result<bool> {
    let poisoned: Option<i64> = sqlx::query_scalar(
        "SELECT is_poisoned FROM projection_cursors
         WHERE projection_name='run_summaries' AND source_name='runs'",
    )
    .fetch_optional(&fixture.pool)
    .await?;
    Ok(poisoned.unwrap_or(0) != 0)
}

#[tokio::test]
async fn startup_projection_lifecycle_replays_a_rebuild_that_only_lost_its_queue_turn() -> Result<()>
{
    let fixture = Fixture::with_slots(2).await?;
    let backlog = canonical_backlog(&fixture).await?;
    // The startup job only logs this result, so observe the rebuild itself. A late
    // write can still publish the summary after its caller has reported a timeout.
    let rebuilt =
        db::repos::projections::rebuild_after_recovery(&fixture.pool, fixture.run, std::future::pending())
            .await;
    let written = backlog.join_all().await;
    let frozen = summary_cursor_is_frozen(&fixture).await?;
    fixture.finish().await?;
    anyhow::ensure!(
        written
            .iter()
            .all(|result| matches!(result, db::write_class::WriteResult::Committed)),
        "a canonical write did not finish: {written:?}"
    );
    rebuilt.context("a queue timeout became a failed startup rebuild")?;
    anyhow::ensure!(!frozen, "a queue timeout froze the run summary cursor");
    Ok(())
}

#[tokio::test]
async fn startup_projection_lifecycle_shutdown_ends_replay_pauses_without_freezing_the_cursor()
-> Result<()> {
    // Shutdown has five seconds for every retained job. The next start rebuilds
    // an active run again, so its pauses must not spend that budget here.
    let fixture = Fixture::with_slots(2).await?;
    let mut backlog = canonical_backlog(&fixture).await?;
    fixture
        .service
        .spawn_startup_read_projection(fixture.run)
        .await?;
    fixture.service.shutdown_startup_read_projections().await?;
    let mut finished = 0;
    while backlog.try_join_next().is_some() {
        finished += 1;
    }
    let left = backlog.join_all().await.len();
    let frozen = summary_cursor_is_frozen(&fixture).await?;
    // The next start needs no operator: it publishes what this one gave up.
    db::repos::projections::rebuild_after_recovery(
        &fixture.pool,
        fixture.run,
        std::future::pending(),
    )
    .await?;
    fixture.finish().await?;
    anyhow::ensure!(
        left > 0,
        "shutdown waited for the whole backlog of {finished} writes instead of ending the replay"
    );
    anyhow::ensure!(!frozen, "an interrupted replay froze the run summary cursor");
    Ok(())
}
