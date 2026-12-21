use super::*;
use tokio::sync::watch;
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(10);

#[tokio::test]
async fn advance_dispatch_failed_invoke_wakes_only_after_continuation_commits() {
    let (_root, pool, writer, _executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    let id = format!("invoke-{run}");
    let continuation = format!("advance-after-invoke:{id}");
    let queue = WorkQueue::new(pool.clone());
    queue
        .enqueue_with_id(
            id.clone(),
            WorkItemKind::InvokeAgent,
            Some(run),
            Some("failed-stage".into()),
            serde_json::json!({"run_id":run, "stage_id":"failed-stage", "agent_id":"reviewer"}),
        )
        .await
        .unwrap();
    // Consume the initial enqueue permit before observing the settlement.
    timeout(DEADLINE, queue.ready_notified()).await.unwrap();
    let mut wake = Box::pin(queue.ready_notified());
    assert!(!wake.as_mut().enable());
    let reject_continuation=crate::pg_fixture::WriteProbe::install(&pool,"work_items","INSERT",
        "NEW.kind='advance_run'","RAISE EXCEPTION 'reject continuation'").await.unwrap();
    let rolled_back = queue.fail(&id, "provider rejected request").await;
    let premature = wake.as_mut().enable();
    reject_continuation.remove()
        .await
        .unwrap();
    queue.fail(&id, "provider rejected request").await.unwrap();
    let prompt = wake.as_mut().enable();
    let next = work_items::find_by_id(&pool, &continuation)
        .await
        .unwrap()
        .unwrap();
    writer.shutdown().await;
    pool.close().await;
    assert!(rolled_back.is_err() && !premature);
    assert!(prompt, "the coordinator should not need its fallback timer");
    assert_eq!(next.kind, WorkItemKind::AdvanceRun);
    assert_eq!(next.run_id, Some(run));
    assert_eq!(next.status, WorkItemStatus::Pending);
}

#[tokio::test]
async fn advance_dispatch_wakes_and_starts_while_provider_admission_is_held() {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    let queue = executor.work_queue.clone();
    sqlx::query("UPDATE work_items SET scheduled_at='2999-01-01T00:00:00Z'")
        .execute(&pool)
        .await
        .unwrap();
    let held = executor.advance_runtime.provider.lock().await;
    let (turns, mut observed) = watch::channel(ProviderTurn::Blocked);
    let provider = observed.clone();
    let phase = Arc::new(advance_ownership::QueueWakeAfterProcess::default());
    let worker = executor.clone();
    let runner = tokio::spawn(advance_ownership::QUEUE_WAKE_AFTER_PROCESS.scope(
        phase.clone(),
        async move {
            tokio::join!(
                Box::pin(worker.run_queue_worker(DispatchLane::Coordinator(turns))),
                Box::pin(worker.run_queue_worker(DispatchLane::Provider(provider))),
            );
        },
    ));
    timeout(DEADLINE, observed.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*observed.borrow_and_update(), ProviderTurn::Ready);
    let item_id = format!("prompt-advance-{run}");
    queue
        .enqueue_with_id(
            item_id.clone(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .unwrap();
    let started = timeout(DEADLINE, phase.entered.notified()).await.is_ok();
    let owner = advance_ownership::queue_wake_test_owner(&executor, &item_id, 1);
    phase.proceed.notify_one();
    drop(held);
    let drained = executor.shutdown_advances(DEADLINE).await;
    timeout(DEADLINE, runner).await.unwrap().unwrap();
    writer.shutdown().await;
    pool.close().await;
    assert!(started && owner.is_some() && drained);
}

#[tokio::test]
async fn advance_dispatch_startup_repair_revokes_pending_provider_turn() {
    let (_root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let (turns, mut observed) = watch::channel(ProviderTurn::Blocked);
    let first = executor.claim_runtime_prefix(Some(&turns)).await.unwrap();
    assert!(first.is_none());
    assert_eq!(*observed.borrow_and_update(), ProviderTurn::Ready);
    executor
        .work_queue
        .enqueue_with_id(
            "startup-repair".into(),
            WorkItemKind::StartupRepair,
            None,
            None,
            serde_json::json!({}),
        )
        .await
        .unwrap();
    let claimed = executor.claim_runtime_prefix(Some(&turns)).await.unwrap();
    let verdict = *observed.borrow_and_update();
    writer.shutdown().await;
    pool.close().await;
    assert!(
        matches!(claimed, Some(advance_ownership::RuntimeClaim::Other(item))
        if item.kind == WorkItemKind::StartupRepair)
    );
    assert_eq!(verdict, ProviderTurn::Blocked);
}

#[tokio::test]
async fn advance_dispatch_missing_authority_revokes_pending_provider_turn() {
    let (_root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let (turns, mut observed) = watch::channel(ProviderTurn::Blocked);
    let first = executor.claim_runtime_prefix(Some(&turns)).await.unwrap();
    assert!(first.is_none());
    assert_eq!(*observed.borrow_and_update(), ProviderTurn::Ready);
    // Lose the actual PostgreSQL owner while its repository pool and
    // the provider's ready notification are still live.
    let authority = db::review_storage::backend_for(&pool).await.unwrap().unwrap();
    authority.close().await;
    assert!(!pool.is_closed());
    let result = executor.claim_runtime_prefix(Some(&turns)).await;
    let verdict = *observed.borrow_and_update();
    writer.shutdown().await;
    pool.close().await;
    assert!(result.is_err());
    assert_eq!(verdict, ProviderTurn::Blocked);
}

#[tokio::test]
async fn advance_dispatch_shutdown_retains_blocked_provider_until_drained() {
    let (_root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let (turns, mut observed) = watch::channel(ProviderTurn::Ready);
    let held = executor.advance_runtime.provider.lock().await;
    let complete = executor.shutdown_advances(Duration::ZERO).await;
    let claim = executor.claim_runtime_prefix(Some(&turns)).await.unwrap();
    let verdict = *observed.borrow_and_update();
    drop(held);
    let drained = executor.shutdown_advances(DEADLINE).await;
    writer.shutdown().await;
    pool.close().await;
    assert!(!complete && claim.is_none() && drained);
    assert_eq!(verdict, ProviderTurn::Blocked);
}
