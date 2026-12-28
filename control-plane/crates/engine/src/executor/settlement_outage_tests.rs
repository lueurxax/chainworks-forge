//! The production work loop against a PostgreSQL that drops the connection
//! carrying a settlement write. The claimed attempt must not stay `running`
//! once the server answers again.
use super::*;
use crate::pg_fixture::WriteProbe;
use db::repos::review_source_access::{configure, PolicyRule, Recipient};
use std::future::Future;

const WAIT: Duration = Duration::from_secs(60);

async fn eventually<T, Fut: Future<Output = Option<T>>>(what: &str, mut check: impl FnMut() -> Fut) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = check().await { return value; }
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        sleep(Duration::from_millis(50)).await;
    }
}

async fn settled(f: &Fixture, status: WorkItemStatus) -> db::work_item::WorkItem {
    eventually(&format!("the attempt to become {status}"), || async {
        Some(f.item_row().await).filter(|item| item.status == status)
    }).await
}

async fn dropped(probe: &WriteProbe) {
    eventually("the write to be dropped", || async { (probe.dropped().await.unwrap() > 0).then_some(()) }).await;
}

async fn with_worker<T>(f: &Fixture, body: impl Future<Output = T>) -> T {
    let worker = Arc::new(f.executor.clone());
    let running = tokio::spawn({ let worker = worker.clone(); async move { worker.run_loop().await } });
    let value = body.await;
    assert!(worker.shutdown_advances(Duration::from_secs(5)).await, "shutdown must not wait for the outage to end");
    tokio::time::timeout(WAIT, running).await.unwrap().unwrap();
    value
}

async fn unanswered_access_check(f: &Fixture) -> WriteProbe {
    WriteProbe::drop_connection(&f.pool, "publication_guards", "INSERT",
        "NEW.relation='control_review_unconfined_provider_owners'").await.unwrap()
}

async fn unanswered_requeue(f: &Fixture) -> WriteProbe {
    WriteProbe::drop_connection(&f.pool, "work_items", "UPDATE",
        "NEW.kind='invoke_agent' AND OLD.status='running' AND NEW.status='pending'").await.unwrap()
}

async fn deny(f: &Fixture) {
    configure(&f.pool, f.run, 0, &[PolicyRule {
        recipient: Recipient::Agent {
            run_id: f.run, stage_execution_id: f.stage.clone(), role_id: "code_writer".into(),
            agent_execution_id: f.execution_key.clone(),
        },
        source_name: "restricted_review".into(), allowed: false,
    }]).await.unwrap();
}

#[tokio::test]
async fn unanswered_requeue_does_not_strand_the_attempt() {
    let f = running_fixture(false, true).await;
    f.requeue_after_projection_timeout(true).await;
    let check = unanswered_access_check(&f).await;
    let requeue = unanswered_requeue(&f).await;
    with_worker(&f, async {
        dropped(&requeue).await;
        assert_eq!(f.item_row().await.status, WorkItemStatus::Running);
        requeue.remove().await.unwrap();
        check.remove().await.unwrap();
        let item = settled(&f, WorkItemStatus::Pending).await;
        assert_eq!(item.last_error.as_deref(),
            Some("transient_persistence_contention: input_context_review_source_check_unavailable"));
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
        sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1")
            .bind(&f.item).execute(&f.pool).await.unwrap();
        eventually("the agent to start", || async { (f.calls.load(Ordering::SeqCst) == 1).then_some(()) }).await;
    }).await;
    assert_eq!(f.execution_count().await, 1);
}

#[tokio::test]
async fn unanswered_failure_does_not_strand_the_attempt() {
    let f = running_fixture(false, true).await;
    deny(&f).await;
    f.requeue_after_projection_timeout(true).await;
    let failure = WriteProbe::drop_connection(&f.pool, "work_items", "UPDATE",
        "NEW.kind='invoke_agent' AND OLD.status='running' AND NEW.status='failed'").await.unwrap();
    with_worker(&f, async {
        dropped(&failure).await;
        assert_eq!(f.item_row().await.status, WorkItemStatus::Running);
        failure.remove().await.unwrap();
        let item = settled(&f, WorkItemStatus::Failed).await;
        assert_eq!(item.last_error.as_deref(), Some("input_context_review_source_access_denied"));
    }).await;
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
}

/// Startup recovery owns the attempt after a stop, so the claim must survive.
#[tokio::test]
async fn stopping_leaves_an_unanswered_attempt_to_startup_recovery() {
    let f = running_fixture(false, true).await;
    f.requeue_after_projection_timeout(true).await;
    let check = unanswered_access_check(&f).await;
    let requeue = unanswered_requeue(&f).await;
    with_worker(&f, dropped(&requeue)).await;
    assert_eq!(f.item_row().await.status, WorkItemStatus::Running);
    let claim: String = sqlx::query_scalar("SELECT claim_state FROM artifact_source_generation_claims WHERE agent_execution_id=$1")
        .bind(&f.execution_key).fetch_one(&f.pool).await.unwrap();
    assert_eq!(claim, "active");
    requeue.remove().await.unwrap();
    check.remove().await.unwrap();
}

/// Work without a provider runs inline and settles through the same steps.
#[tokio::test]
async fn unanswered_completion_does_not_strand_other_work() {
    let f = running_fixture(false, true).await;
    let id = format!("rebuild:{}", f.run);
    let probe = WriteProbe::drop_connection(&f.pool, "work_items", "UPDATE",
        "NEW.kind='rebuild_projection' AND NEW.status='completed'").await.unwrap();
    f.queue.enqueue_with_id(id.clone(), WorkItemKind::RebuildProjection, Some(f.run), None,
        serde_json::json!({"run_id": f.run})).await.unwrap();
    let status = || async { work_items::find_by_id(&f.pool, &id).await.unwrap().unwrap().status };
    with_worker(&f, async {
        dropped(&probe).await;
        assert_eq!(status().await, WorkItemStatus::Running);
        probe.remove().await.unwrap();
        eventually("the rebuild to complete", || async {
            (status().await == WorkItemStatus::Completed).then_some(())
        }).await;
    }).await;
}

#[tokio::test]
async fn unanswered_close_does_not_leave_the_execution_running() {
    let f = running_fixture(false, true).await;
    let probe = WriteProbe::drop_connection(&f.pool, "publication_guards", "UPDATE",
        "NEW.relation='control_agent_executions' AND NEW.facts->>'lifecycle_status'='failed'").await.unwrap();
    let item = f.item_row().await;
    let settle = f.executor.settle_claimed(&item, Err(anyhow::anyhow!("provider_failed")));
    tokio::join!(settle, async {
        dropped(&probe).await;
        probe.remove().await.unwrap();
    });
    let execution: String = sqlx::query_scalar("SELECT status FROM agent_executions WHERE id=$1")
        .bind(&f.execution_key).fetch_one(&f.pool).await.unwrap();
    assert_eq!((f.item_row().await.status, execution.as_str()), (WorkItemStatus::Failed, "failed"));
}

/// Leaves this store without a free connection for longer than one whole check
/// waits, then lets `work` have its answer. Other tests on the server go on.
async fn while_unanswered<T>(f: &Fixture, work: impl Future<Output = T>) -> T {
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await.unwrap());
    }
    let (value, ()) = tokio::join!(work, async {
        sleep(db::review_storage::REMOTE_DEADLINE + Duration::from_secs(1)).await;
        drop(held);
    });
    value
}

async fn settle_after_outage(f: &Fixture, outcome: Result<()>) -> db::work_item::WorkItem {
    let item = f.item_row().await;
    while_unanswered(f, f.executor.settle_claimed(&item, outcome)).await;
    f.item_row().await
}

/// An outage must not hand a release the operator holds to the failure path.
#[tokio::test]
async fn a_release_hold_check_waits_for_its_answer() {
    let f = running_fixture(false, true).await;
    let held = while_unanswered(&f, f.executor.operator_holds_release(f.run, f.execution)).await;
    assert!(!held.unwrap());
}

#[tokio::test]
async fn an_accepted_result_is_not_failed_by_an_outage() {
    let f = fixture_with_storage(true, false, true).await;
    let item = settle_after_outage(&f, Err(anyhow::anyhow!("post_commit_failure"))).await;
    assert_eq!((item.status, item.last_error), (WorkItemStatus::Completed, None));
    assert_eq!(advance_after_invoke_count(&f).await, 1);
}

/// Nothing was sent, so even a write-enabled attempt has nothing to reconcile.
#[tokio::test]
async fn an_undecided_attempt_is_requeued_after_an_outage() {
    let f = running_fixture(false, true).await;
    sqlx::query("UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{worktree_write_enabled}','true')::text WHERE id=$1")
        .bind(&f.item).execute(&f.pool).await.unwrap();
    let undecided = anyhow::Error::new(db::review_storage::StorageError::Unavailable)
        .context(accepted_output_result::UndecidedBeforeDispatch);
    let item = settle_after_outage(&f, Err(undecided)).await;
    assert_eq!(item.status, WorkItemStatus::Pending, "{:?}", item.last_error);
}

/// A requeued invocation keeps its execution id, so a late settlement of the
/// old attempt would otherwise look like one of the new attempt.
#[tokio::test]
async fn a_late_settlement_leaves_the_next_attempt_alone() {
    let f = running_fixture(false, true).await;
    let expected = Some(f.execution);
    let old = f.item_row().await;
    sqlx::query("UPDATE work_items SET attempt_count=attempt_count+1 WHERE id=$1")
        .bind(&f.item).execute(&f.pool).await.unwrap();
    assert!(!f.queue.requeue_claimed_attempt(&old, "late", expected).await.unwrap());
    assert!(!f.queue.fail_claimed_attempt(&old, "late", expected).await.unwrap());
    let current = f.item_row().await;
    assert_eq!((current.status.clone(), current.last_error.clone()), (WorkItemStatus::Running, None));

    assert!(f.queue.requeue_claimed_attempt(&current, "outage", expected).await.unwrap());
    // The same attempt again, as after a landed write whose reply was lost.
    assert!(!f.queue.requeue_claimed_attempt(&current, "outage", expected).await.unwrap());
    assert!(!f.queue.fail_claimed_attempt(&current, "outage", expected).await.unwrap());
    assert_eq!(f.item_row().await.status, WorkItemStatus::Pending);
}

#[tokio::test]
async fn a_landed_requeue_stands_without_its_projection() {
    let f = running_fixture(false, true).await;
    let probe = WriteProbe::drop_connection(&f.pool, "scheduler_reports", "INSERT", "TRUE").await.unwrap();
    let item = f.item_row().await;
    assert!(f.queue.requeue_claimed_attempt(&item, "outage", Some(f.execution)).await.unwrap());
    assert!(probe.dropped().await.unwrap() > 0, "the projection refresh must have been lost");
    assert_eq!(f.item_row().await.status, WorkItemStatus::Pending);
    probe.remove().await.unwrap();
}
