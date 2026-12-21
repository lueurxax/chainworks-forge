//! Real SQLite commits, the production idle waiter and physical owners.
use super::*;
use chrono::Utc;
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll, Wake, Waker},
};

struct NoopWake;
impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}

fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
    let waker = Waker::from(Arc::new(NoopWake));
    future.poll(&mut Context::from_waker(&waker))
}

// Every caller finishes real native awaits before entering here. There is no
// await while paused, so SQLite worker completion cannot auto-advance time.
fn production_waiter_is_prompt(wake: Pin<&mut tokio::sync::futures::Notified<'_>>) -> bool {
    tokio::time::pause();
    let zero = tokio::time::Instant::now();
    let mut waiter = Box::pin(wait_for_queue_ready(wake));
    let prompt = poll_once(waiter.as_mut()).is_ready();
    let unchanged = tokio::time::Instant::now() == zero;
    drop(waiter);
    tokio::time::resume();
    prompt && unchanged
}

fn drain_hint(queue: &WorkQueue) {
    let mut wake = Box::pin(queue.ready_notified());
    wake.as_mut().enable();
    let _ = poll_once(wake.as_mut());
}

fn item(id: &str, kind: WorkItemKind, run: Option<RunId>, at: chrono::DateTime<Utc>) -> WorkItem {
    WorkItem {
        id: id.into(),
        kind,
        payload_json: run.map_or_else(
            || "{}".into(),
            |run| serde_json::json!({"run_id":run}).to_string(),
        ),
        status: WorkItemStatus::Pending,
        run_id: run,
        stage_id: None,
        created_at: at,
        scheduled_at: at,
        attempt_count: 0,
        last_error: None,
    }
}

async fn seed_run(pool: &PgPool, root: &std::path::Path) -> RunId {
    let run = RunId::new();
    let idea = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'Queue wake','Queue wake',$2)",
    )
    .bind(&idea)
    .bind(&now)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES($1,$2,'running','queue-wake','Queue wake',$3,$4,$5,'gate')")
        .bind(run.to_string()).bind(idea).bind(root.to_str().unwrap())
        .bind(root.join("artifacts").to_str().unwrap()).bind(now).execute(pool).await.unwrap();
    run
}

#[tokio::test]
async fn queue_wakeup_committed_enqueue_wakes_production_waiter() {
    let (root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let run = seed_run(&pool, root.path()).await;
    let queue = executor.work_queue.clone();
    let mut wake = Box::pin(queue.ready_notified());
    wake.as_mut().enable();
    assert!(queue.claim_next().await.unwrap().is_none());
    // The real commit lands after the empty claim but before polling the idle
    // future, reproducing the missed-wake race without a timing threshold.
    queue
        .enqueue_with_id(
            "committed-wake".into(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .unwrap();
    let prompt = production_waiter_is_prompt(wake.as_mut());
    drop(wake);
    let claimed = queue.claim_next().await.unwrap().unwrap();
    writer.shutdown().await;
    pool.close().await;
    assert_eq!(claimed.id, "committed-wake");
    assert!(
        prompt,
        "committed enqueue remained behind the old100ms production idle wait"
    );
}

#[tokio::test]
async fn queue_wakeup_dropped_waiter_preserves_committed_work_and_permit() {
    let (root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let run = seed_run(&pool, root.path()).await;
    let queue = executor.work_queue.clone();
    let mut abandoned = Box::pin(queue.ready_notified());
    abandoned.as_mut().enable();
    drop(abandoned);
    queue
        .enqueue_with_id(
            "after-waiter-drop".into(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .unwrap();
    let mut replacement = Box::pin(queue.ready_notified());
    replacement.as_mut().enable();
    let prompt = production_waiter_is_prompt(replacement.as_mut());
    drop(replacement);
    let claimed = queue.claim_next().await.unwrap().unwrap();
    writer.shutdown().await;
    pool.close().await;
    assert_eq!(claimed.id, "after-waiter-drop");
    assert!(prompt, "a committed hint before registration was lost");
}

#[tokio::test]
async fn queue_wakeup_separate_queue_retains_original100ms_fallback() {
    let (root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let run = seed_run(&pool, root.path()).await;
    let consumer = executor.work_queue.clone();
    let distinct = WorkQueue::new(pool.clone());
    let mut wake = Box::pin(consumer.ready_notified());
    wake.as_mut().enable();
    assert!(consumer.claim_next().await.unwrap().is_none());
    distinct
        .enqueue_with_id(
            "independent-queue".into(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .unwrap();
    tokio::time::pause();
    let zero = tokio::time::Instant::now();
    let mut waiter = Box::pin(wait_for_queue_ready(wake.as_mut()));
    let pending = poll_once(waiter.as_mut()).is_pending();
    // Let the actual timer driver deliver the original fallback. `advance`
    // does not guarantee expired timers have been processed before returning.
    waiter.as_mut().await;
    let elapsed = tokio::time::Instant::now() - zero;
    drop(waiter);
    tokio::time::resume();
    drop(wake);
    let claimed = consumer.claim_next().await.unwrap().unwrap();
    writer.shutdown().await;
    pool.close().await;
    assert!(pending);
    // Tokio rounds timer deadlines to its millisecond granularity.
    assert!((Duration::from_millis(100)..=Duration::from_millis(101)).contains(&elapsed));
    assert_eq!(claimed.id, "independent-queue");
}

#[tokio::test]
async fn queue_wakeup_rollback_never_notifies_or_publishes_pending_work() {
    let (root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let run = seed_run(&pool, root.path()).await;
    let queue = executor.work_queue.clone();
    let mut wake = Box::pin(queue.ready_notified());
    wake.as_mut().enable();
    let mut tx = db::writer::begin_repository_transaction(&pool, "work_items.enqueue")
        .await
        .unwrap();
    work_items::enqueue_tx(
        &mut tx,
        &item(
            "rolled-back-wake",
            WorkItemKind::AdvanceRun,
            Some(run),
            Utc::now(),
        ),
    )
    .await
    .unwrap();
    let before_commit = poll_once(wake.as_mut()).is_pending();
    tx.rollback().await.unwrap();
    let after_rollback = poll_once(wake.as_mut()).is_pending();
    drop(wake);
    let absent = work_items::find_by_id(&pool, "rolled-back-wake")
        .await
        .unwrap()
        .is_none();
    // Exercise the real producer's failed transaction too. A notification
    // placed before its awaited commit would be observable by this waiter.
    let reject_failed_wake=crate::pg_fixture::WriteProbe::install(&pool,"work_items","INSERT",
        "NEW.id='failed-enqueue-wake'","RAISE EXCEPTION 'test-owned failed enqueue'").await.unwrap();
    let mut failed_wake = Box::pin(queue.ready_notified());
    failed_wake.as_mut().enable();
    let failed = queue
        .enqueue_with_id(
            "failed-enqueue-wake".into(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .is_err();
    let failed_did_not_notify = poll_once(failed_wake.as_mut()).is_pending();
    drop(failed_wake);
    let failed_absent = work_items::find_by_id(&pool, "failed-enqueue-wake")
        .await
        .unwrap()
        .is_none();
    reject_failed_wake.remove()
        .await
        .unwrap();
    writer.shutdown().await;
    pool.close().await;
    assert!(before_commit && after_rollback && absent);
    assert!(failed && failed_did_not_notify && failed_absent);
}

#[tokio::test]
async fn queue_wakeup_hints_preserve_future_due_repair_and_stop_fences() {
    let (root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let run = seed_run(&pool, root.path()).await;
    let queue = executor.work_queue.clone();
    work_items::enqueue(
        &pool,
        &item(
            "future-wake",
            WorkItemKind::AdvanceRun,
            Some(run),
            Utc::now() + chrono::Duration::hours(1),
        ),
    )
    .await
    .unwrap();
    queue
        .enqueue_with_id(
            "due-wake".into(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .unwrap();
    let due = queue.claim_next().await.unwrap().unwrap();
    queue.complete(&due.id).await.unwrap();
    let future_held = queue.claim_next().await.unwrap().is_none();
    work_items::enqueue(
        &pool,
        &item(
            "repair-wake",
            WorkItemKind::StartupRepair,
            None,
            Utc::now() - chrono::Duration::seconds(1),
        ),
    )
    .await
    .unwrap();
    queue
        .enqueue_with_id(
            "behind-repair".into(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .unwrap();
    let repair = queue.claim_next().await.unwrap().unwrap();
    let repair_held = queue.claim_next().await.unwrap().is_none();
    // Clear the repair before testing shutdown, so its independent fence
    // cannot conceal a broken stopping-admission guard.
    queue.complete(&repair.id).await.unwrap();
    let stopped = executor.shutdown_advances(Duration::from_secs(2)).await;
    queue
        .enqueue_with_id(
            "after-stop-wake".into(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .unwrap();
    let after_stop = executor.claim_next_processing_item().await.unwrap();
    let stop_held = after_stop.is_none();
    if let Some(task) = after_stop.and_then(|claimed| claimed.advance) {
        let _ = task.join().await;
    }
    writer.shutdown().await;
    pool.close().await;
    assert_eq!(due.id, "due-wake");
    assert_eq!(repair.id, "repair-wake");
    assert!(future_held && repair_held && stopped && stop_held);
}

fn handler_result_json(result: &crate::command_handler::CommandResult) -> serde_json::Value {
    use crate::command_handler::CommandResult;
    match result {
        CommandResult::StageApproved { approval_id } => {
            serde_json::json!({"StageApproved":{"approval_id":approval_id}})
        }
        CommandResult::StageRetryScheduled {
            run_id,
            stage_id,
            legacy_discovery_override_id,
            retry_instruction_binding_id,
        } => serde_json::json!({"StageRetryScheduled":{
            "run_id":run_id,"stage_id":stage_id,
            "legacy_discovery_override_id":legacy_discovery_override_id,
            "retry_instruction_binding_id":retry_instruction_binding_id,
        }}),
        _ => panic!("unexpected queue wake fixture command result"),
    }
}

async fn handler_commit_case(approve: bool) -> (bool, i64, i64, bool) {
    let (root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let run = seed_run(&pool, root.path()).await;
    let stage = domain::ids::StageExecutionId::new();
    let status = if approve {
        "waiting_approval"
    } else {
        "failed"
    };
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,stage_type,iteration,attempt_number) VALUES($1,$2,'gate','Gate',$3,$4,'manual_gate',1,1)")
        .bind(stage.to_string()).bind(run.to_string()).bind(status).bind(Utc::now().to_rfc3339())
        .execute(&pool).await.unwrap();
    let approval = domain::ids::ApprovalId::new();
    if approve {
        db::repos::approvals::insert(
            &pool,
            &domain::approval::Approval {
                id: approval,
                run_id: run,
                stage_id: "gate".into(),
                decision: domain::approval::ApprovalDecision::Requested,
                requested_at: Utc::now(),
                decided_at: None,
                comment: None,
                expires_at: None,
            },
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id) VALUES($1,$2)")
            .bind(approval.to_string()).bind(stage.to_string()).execute(&pool).await.unwrap();
    }
    let queue = executor.work_queue.clone();
    let handler = crate::command_handler::CommandHandler::new(
        pool.clone(),
        executor.events.clone(),
        queue.clone(),
    );
    let mut wake = Box::pin(queue.ready_notified());
    wake.as_mut().enable();
    assert!(queue.claim_next().await.unwrap().is_none());
    let request = uuid::Uuid::new_v4().to_string();
    let command = if approve {
        domain::commands::Command::ResolveApproval(domain::commands::ResolveApprovalCmd {
            approval_id: approval,
            decision: domain::commands::ApprovalResolutionDecision::Approved,
            rationale: None,
            run_id: run,
            stage_id: "gate".into(),
            idempotency_key: None,
            request_id: Some(request.clone()),
        })
    } else {
        domain::commands::Command::RetryStage(domain::commands::RetryStageCmd {
            run_id: run,
            stage_id: "gate".into(),
            consume_quota_budget_now: false,
            agent_execution_id: None,
            legacy_discovery_override_policy: None,
            legacy_discovery_override_reason: None,
            operator_instruction: None,
            request_id: Some(request.clone()),
        })
    };
    let committed = handler
        .handle(
            command.clone(),
            domain::commands::CallerContext::test_fixture(),
        )
        .await
        .unwrap();
    let prompt = production_waiter_is_prompt(wake.as_mut());
    drop(wake);
    // The first committed hint was consumed. Replaying the same actual
    // request must preserve its result and durable journal without hinting work.
    let mut replay_wake = Box::pin(queue.ready_notified());
    replay_wake.as_mut().enable();
    let replay = handler
        .handle(command, domain::commands::CallerContext::test_fixture())
        .await
        .unwrap();
    let replay_quiet = poll_once(replay_wake.as_mut()).is_pending();
    drop(replay_wake);
    // Both commands must return the actual durable journal key. A fresh
    // response key cannot be reconciled after a lost acknowledgement.
    assert!(!committed.journal_id.is_empty());
    assert_eq!(replay.journal_id, committed.journal_id);
    let original_journal: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM command_journal WHERE id=$1 AND result_status='completed'",
    )
    .bind(&committed.journal_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let exact_replay = original_journal == 1
        && handler_result_json(&committed.result) == handler_result_json(&replay.result);
    let journal: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM command_journal WHERE result_status='completed' AND forge.field(payload_json,'$.ResolveApproval.request_id')=$1 OR result_status='completed' AND forge.field(payload_json,'$.RetryStage.request_id')=$1")
        .bind(request).fetch_one(&pool).await.unwrap();
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='advance_run' AND status='pending'")
        .bind(run.to_string()).fetch_one(&pool).await.unwrap();
    writer.shutdown().await;
    pool.close().await;
    (prompt, journal, pending, replay_quiet && exact_replay)
}

#[tokio::test]
async fn queue_wakeup_actual_retry_commit_is_prompt() {
    let (prompt, journal, pending, exact_quiet_replay) = handler_commit_case(false).await;
    assert_eq!((journal, pending), (1, 1));
    assert!(exact_quiet_replay);
    assert!(
        prompt,
        "a committed real RetryStage did not wake the production waiter"
    );
}

#[tokio::test]
async fn queue_wakeup_actual_approval_commit_is_prompt() {
    let (prompt, journal, pending, exact_quiet_replay) = handler_commit_case(true).await;
    assert_eq!((journal, pending), (1, 1));
    assert!(exact_quiet_replay);
    assert!(
        prompt,
        "a committed real ResolveApproval did not wake the production waiter"
    );
}

#[tokio::test]
async fn queue_wakeup_permission_denial_does_not_notify_or_enqueue() {
    let (_root, pool, writer, executor, _) = advance_progress_tests::fixture(0).await;
    let queue = executor.work_queue.clone();
    let handler = crate::command_handler::CommandHandler::new(
        pool.clone(),
        executor.events.clone(),
        queue.clone(),
    );
    let mut wake = Box::pin(queue.ready_notified());
    wake.as_mut().enable();
    let denied = handler
        .handle(
            domain::commands::Command::ResolveApproval(domain::commands::ResolveApprovalCmd {
                approval_id: domain::ids::ApprovalId::new(),
                decision: domain::commands::ApprovalResolutionDecision::Approved,
                rationale: None,
                run_id: RunId::new(),
                stage_id: "not-authorized".into(),
                idempotency_key: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            domain::commands::CallerContext::mcp(
                "observer",
                &domain::commands::PrincipalClass::Observer,
                "approvals.resolve",
            ),
        )
        .await
        .is_err();
    let no_hint = poll_once(wake.as_mut()).is_pending();
    drop(wake);
    let no_work = queue.claim_next().await.unwrap().is_none();
    writer.shutdown().await;
    pool.close().await;
    assert!(denied && no_hint && no_work);
}

struct AbortOwned(tokio::task::AbortHandle);
impl Drop for AbortOwned {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test]
async fn queue_wakeup_after_physical_advance_owner_release_is_prompt() {
    use super::advance_ownership::{QueueWakeAfterProcess, QUEUE_WAKE_AFTER_PROCESS};
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    let phase = Arc::new(QueueWakeAfterProcess::default());
    let claimed = QUEUE_WAKE_AFTER_PROCESS
        .scope(phase.clone(), executor.claim_next_processing_item())
        .await
        .unwrap()
        .unwrap();
    let task = claimed.advance.unwrap();
    tokio::time::timeout(Duration::from_secs(30), phase.entered.notified())
        .await
        .unwrap();
    let owner =
        super::advance_ownership::queue_wake_test_owner(&executor, &format!("advance-{run}"), 1)
            .unwrap();
    let holder = advance_progress_tests::hold_checkpoint_export(run).await;
    let holder_guard = AbortOwned(holder.abort_handle());
    let observed=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","INSERT OR UPDATE",
       "NEW.relation='control_run_state_projections'","INSERT INTO @log@(entry) VALUES('1')").await.unwrap();
    let projection = {
        let pool = pool.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            owner
                .scope(projections::rebuild_all_for_run(&pool, run))
                .await
        })
    };
    let projection_guard = AbortOwned(projection.abort_handle());
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let count=observed.entries().await.unwrap().len();
            if count > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    executor
        .work_queue
        .enqueue_with_id(
            "same-run-followup-wake".into(),
            WorkItemKind::AdvanceRun,
            Some(run),
            None,
            serde_json::json!({"run_id":run}),
        )
        .await
        .unwrap();
    phase.proceed.notify_one();
    drain_hint(&executor.work_queue);
    let held = executor
        .claim_next_processing_item()
        .await
        .unwrap()
        .is_none();
    let physical_still_active = !owner.drained();
    let mut wake = Box::pin(executor.work_queue.ready_notified());
    wake.as_mut().enable();
    drop(holder_guard);
    let _ = holder.await;
    projection.await.unwrap().unwrap();
    drop(projection_guard);
    task.join().await.unwrap();
    let drained = owner.drained();
    let prompt = production_waiter_is_prompt(wake.as_mut());
    drop(wake);
    let followup = executor
        .claim_next_processing_item()
        .await
        .unwrap()
        .unwrap();
    let exact = followup.item.id == "same-run-followup-wake";
    followup.advance.unwrap().join().await.unwrap();
    writer.shutdown().await;
    pool.close().await;
    assert!(held && physical_still_active && drained && exact);
    assert!(
        prompt,
        "drained native AdvanceRun owner left its followup behind the old100ms waiter"
    );
}
