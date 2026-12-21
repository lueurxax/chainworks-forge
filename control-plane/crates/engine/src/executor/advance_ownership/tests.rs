use super::*;
use crate::executor::advance_progress_tests::{
    fixture, hold_checkpoint_export, wait_for_checkpoint,
};

#[test]
fn native_advance_owner_retries_uncertain_transition_without_persisting_transport_details() {
    let pending = db::session_store::transition::PublicationPending(
        std::io::Error::from(std::io::ErrorKind::ConnectionReset).into(),
    );
    let error = Error::new(pending).context("lost PostgreSQL COMMIT reply");
    let (phase, finish) = classify_attempt(&Err(error));
    assert_eq!(phase, "transition_publication_pending");
    assert!(matches!(
        finish,
        Some(work_items::AdvanceAttemptFinish::Retry(reason))
            if reason == "transition_publication_pending"
    ));
}

#[test]
fn native_advance_owner_never_retries_a_transition_conflict_by_message() {
    let error =
        anyhow::anyhow!("transition_replay_conflict").context("transition_publication_pending");
    let (phase, finish) = classify_attempt(&Err(error));
    assert_eq!(phase, "failed");
    assert!(matches!(
        finish,
        Some(work_items::AdvanceAttemptFinish::Failed(_))
    ));
}

#[tokio::test]
async fn native_advance_owner_drains_started_writer_and_detached_projection_before_requeue() {
    let (_root, pool, writer, executor, runs) = fixture(1).await;
    let run = runs[0];
    let id = format!("advance-{run}");
    let holder = hold_checkpoint_export(run).await;
    let front = {
        let executor = executor.clone();
        tokio::spawn(async move { executor.process_next_item().await })
    };
    wait_for_checkpoint(&pool, run).await;
    let claim = executor.advance_runtime.claims.find(&id, 1).unwrap();
    let owner = claim.owner.clone();
    let observed=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","INSERT OR UPDATE",
       "NEW.relation='control_run_state_projections'","INSERT INTO @log@(entry) VALUES('1')").await.unwrap();
    let marker=observed.marker_sql();
    // Use the real dedicated-stack projection path. Its caller will be aborted
    // while the physical worker is waiting for the real file export checkpoint.
    let projection = {
        let owner = owner.clone();
        let pool = pool.clone();
        tokio::spawn(async move {
            owner
                .scope(projections::rebuild_all_for_run(&pool, run))
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let count=observed.entries().await.unwrap().len();
            if count > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("dedicated projection worker did not reach its native checkpoint");
    projection.abort();
    let _ = projection.await;
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let started_write = {
        let owner = owner.clone();
        let writer = writer.clone();
        tokio::spawn(async move {
            owner
                .scope(async move {
                    writer
                        .submit(
                            class_a_operation(
                                "fixture.advance_owner",
                                WriteLane::CriticalBarrier,
                                "started-old-writer",
                            ),
                            move |pool| async move {
                                let _ = started_tx.send(());
                                let _ = release_rx.await;
                                sqlx::query(sqlx::AssertSqlSafe(marker))
                                    .execute(&pool)
                                    .await?;
                                Ok(1)
                            },
                        )
                        .await
                })
                .await
        })
    };
    started_rx.await.unwrap();
    let stale = chrono::Utc::now() + chrono::Duration::minutes(10);
    let scheduled = chrono::Utc::now() - chrono::Duration::seconds(3);
    let first = executor
        .recover_stale_advances(stale, scheduled, Duration::from_millis(10))
        .await
        .unwrap();
    let held = work_items::find_by_id(&pool, &id).await.unwrap().unwrap();
    let _ = release_tx.send(());
    let _ = started_write.await;
    // Releasing an already-started writer is necessary but not sufficient: the
    // detached projection must stop too, without releasing its external holder.
    let second = executor
        .recover_stale_advances(stale, scheduled, Duration::from_secs(2))
        .await
        .unwrap();
    let restored = work_items::find_by_id(&pool, &id).await.unwrap().unwrap();
    let cancelled_producer_drained = owner.drained();
    holder.abort();
    let _ = holder.await;
    let _ = front.await;
    // A failed assertion must not strand the dedicated worker on a test lock.
    tokio::time::timeout(Duration::from_secs(3), owner.wait_drained())
        .await
        .unwrap();
    let probe=observed.entries().await.unwrap().last().unwrap().parse::<i64>().unwrap();
    writer.shutdown().await;
    assert_eq!(
        first, 0,
        "watchdog released the fence before a started old writer finished"
    );
    assert_eq!(
        (held.status, held.attempt_count),
        (WorkItemStatus::Running, 1)
    );
    assert_eq!(
        second, 1,
        "cancelled dedicated projection outlived its owner instead of draining"
    );
    assert_eq!(
        (restored.status, restored.attempt_count),
        (WorkItemStatus::Pending, 2)
    );
    assert!(
        cancelled_producer_drained,
        "old physical work remained after the watchdog released ownership"
    );
    assert_eq!(
        probe, 100,
        "already-started writer work was not awaited through its actual effect"
    );
}

#[tokio::test]
async fn native_advance_owner_shutdown_stops_admission_and_preserves_restart_recovery() {
    let (_root, pool, writer, executor, runs) = fixture(1).await;
    let run = runs[0];
    let id = format!("advance-{run}");
    let holder = hold_checkpoint_export(run).await;
    let front = {
        let executor = executor.clone();
        tokio::spawn(async move { executor.process_next_item().await })
    };
    wait_for_checkpoint(&pool, run).await;
    assert!(executor.shutdown_advances(Duration::from_secs(2)).await);
    assert!(
        !executor.process_next_item().await.unwrap(),
        "shutdown admitted another coordinator"
    );
    let changed = work_items::requeue_stale_running_advance_items(
        &pool,
        chrono::Utc::now() + chrono::Duration::minutes(10),
        chrono::Utc::now() - chrono::Duration::seconds(3),
        "dead-process-startup-recovery",
    )
    .await
    .unwrap();
    assert_eq!(
        changed, 1,
        "a drained/dead owner prevented ordinary restart recovery"
    );
    let next = executor.work_queue.claim_next().await.unwrap().unwrap();
    assert!(
        !work_items::finish_advance_attempt(
            &pool,
            &id,
            1,
            work_items::AdvanceAttemptFinish::Completed
        )
        .await
        .unwrap(),
        "an older attempt completed the newly claimed queue row"
    );
    let still_running = work_items::find_by_id(&pool, &id).await.unwrap().unwrap();
    assert_eq!(
        (still_running.status, still_running.attempt_count),
        (WorkItemStatus::Running, next.attempt_count)
    );
    assert!(work_items::finish_advance_attempt(
        &pool,
        &id,
        next.attempt_count,
        work_items::AdvanceAttemptFinish::Completed
    )
    .await
    .unwrap());
    holder.abort();
    let _ = holder.await;
    let _ = front.await;
    writer.shutdown().await;
}
