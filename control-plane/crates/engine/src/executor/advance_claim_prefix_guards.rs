#![cfg(test)]

use super::*;
use std::{
    future::Future,
    pin::Pin,
    task::{Context as TaskContext, Poll, Wake, Waker},
};

struct NoopWake;
impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}
fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    future.poll(&mut TaskContext::from_waker(&Waker::from(Arc::new(
        NoopWake,
    ))))
}
async fn work(pool: &PgPool, runs: &[RunId]) -> Result<Vec<WorkItem>> {
    let mut found = Vec::new();
    for run in runs {
        found.push(
            work_items::find_by_id(pool, &format!("advance-{run}"))
                .await?
                .context("real fixture work disappeared")?,
        );
    }
    Ok(found)
}
/// Park the real server inside COMMIT. A deferred trigger runs only after
/// the four-row UPDATE, while the caller still owns uncommitted reservations.
/// Releasing the lock without polling the caller separates physical durability
/// from its acknowledgement even though this path bypasses DbWriter.
pub(super) async fn first_commit<F: Future<Output = ()> + ?Sized>(
    mut runner: Pin<&mut F>,
    pool: &PgPool,
) -> Result<(usize, usize)> {
    let probe = crate::pg_fixture::WriteProbe::at_commit(
        pool, "work_items", "UPDATE",
        "OLD.status='pending' AND NEW.status='running' AND NEW.kind='advance_run'",
        "PERFORM pg_advisory_xact_lock(hashtextextended(NEW.store_id,115943));
         INSERT INTO @log@(entry) VALUES(json_build_array(txid_current(),statement_timestamp(),NEW.id)::text)",
        true,
    ).await?;
    let mut blocker = pool.begin().await?;
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM pg_advisory_xact_lock(hashtextextended(current_setting('chainworks.store_id'),115943))",
    ).fetch_one(&mut *blocker).await?;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let at_commit: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_locks waiter WHERE NOT granted
                 AND locktype='advisory' AND $1=ANY(pg_blocking_pids(waiter.pid)))",
            ).bind(pid).fetch_one(&mut *blocker).await?;
            if at_commit { break; }
            anyhow::ensure!(poll_once(runner.as_mut()).is_pending(), "loop ended before COMMIT");
        }
        anyhow::ensure!(probe.entries().await?.is_empty(), "uncommitted claim visible");
        blocker.rollback().await?;
        loop {
            let entries = probe.entries().await?;
            if entries.is_empty() {
                tokio::task::yield_now().await;
                continue;
            }
            let mut commits = std::collections::HashSet::new();
            let mut statements = std::collections::HashSet::new();
            let mut ids = std::collections::HashSet::new();
            for entry in &entries {
                let (tx, statement, id): (i64, String, String) = serde_json::from_str(entry)?;
                commits.insert(tx);
                statements.insert(statement);
                anyhow::ensure!(ids.insert(id), "duplicate committed queue row");
            }
            anyhow::ensure!(ids.len()==4 && commits.len()==1 && statements.len()==1,
                            "first claim must atomically own four distinct rows");
            probe.remove().await?;
            return Ok((commits.len(), statements.len()));
        }
    }).await.context("real first claim did not commit")?
}
async fn barrier(writer: &Arc<DbWriter>) -> Result<()> {
    let result = writer
        .submit(
            class_a_operation(
                "fixture.prefix_guard_barrier",
                WriteLane::CriticalBarrier,
                "fixture.prefix_guard_barrier",
            ),
            |_| async { Ok(0) },
        )
        .await;
    anyhow::ensure!(
        matches!(result, WriteResult::Committed),
        "real writer barrier did not complete"
    );
    Ok(())
}
fn fresh_executor(pool: &PgPool, writer: &Arc<DbWriter>) -> Arc<BackgroundExecutor> {
    let events = crate::event_bus::new_bus(64);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new_with_db_writer(
        pool.clone(),
        events.clone(),
        queue.clone(),
        writer.clone(),
    ));
    Arc::new(BackgroundExecutor::new(
        pool.clone(),
        queue,
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    ))
}
async fn recover_original_ids(
    pool: &PgPool,
    writer: &Arc<DbWriter>,
    runs: &[RunId],
) -> Result<()> {
    // Existing dead-process recovery, with real current clocks and unchanged
    // exact IDs/payloads. It advances the attempt once; the next claim does too.
    let requeued = work_items::requeue_stale_running_advance_items(
        pool,
        chrono::Utc::now(),
        chrono::Utc::now(),
        "prefix_guard_dead_process",
    )
    .await?;
    anyhow::ensure!(
        requeued == runs.len() as u64,
        "dead-process recovery did not retain the complete original prefix"
    );
    let executor = fresh_executor(pool, writer);
    let copy = executor.clone();
    let mut runner = tokio::spawn(async move { copy.run_loop().await });
    let completed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if work(pool, runs)
                .await?
                .iter()
                .all(|item| item.status == WorkItemStatus::Completed)
            {
                return Ok::<(), anyhow::Error>(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .context("ordinary exact-ID recovery did not complete")
    .and_then(|result| result);
    let drained = executor.shutdown_advances(Duration::from_secs(5)).await;
    let joined = tokio::time::timeout(Duration::from_secs(5), &mut runner).await;
    if joined.is_err() {
        runner.abort();
        let _ = runner.await;
    }
    barrier(writer).await?;
    completed?;
    anyhow::ensure!(
        drained && matches!(joined, Ok(Ok(()))),
        "recovery loop/physical owners did not drain"
    );
    let final_rows = work(pool, runs).await?;
    anyhow::ensure!(
        final_rows
            .iter()
            .zip(runs)
            .all(|(item, run)| item.id == format!("advance-{run}")
                && item.status == WorkItemStatus::Completed
                && item.attempt_count == 3
                && serde_json::from_str::<serde_json::Value>(&item.payload_json).ok()
                    == Some(serde_json::json!({"run_id":run}))),
        "recovery changed exact IDs, attempts or payloads"
    );
    Ok(())
}
async fn close(
    pool: &PgPool,
    writer: &Arc<DbWriter>,
    executor: &Arc<BackgroundExecutor>,
) -> bool {
    let drained = executor.shutdown_advances(Duration::from_secs(5)).await;
    let physical = barrier(writer).await.is_ok();
    writer.shutdown().await;
    pool.close().await;
    drained && physical
}

#[tokio::test(flavor = "current_thread")]
async fn advance_prefix_public_single_caller_consumes_exactly_one() {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(4).await;
    let result: Result<_> = async {
        anyhow::ensure!(
            executor.process_next_item().await?,
            "real single caller found no work"
        );
        barrier(&writer).await?;
        let rows = work(&pool, &runs).await?;
        Ok(rows
            .iter()
            .filter(|item| item.status == WorkItemStatus::Completed && item.attempt_count == 1)
            .count()
            == 1
            && rows
                .iter()
                .filter(|item| item.status == WorkItemStatus::Pending && item.attempt_count == 0)
                .count()
                == 3)
    }
    .await;
    let clean = close(&pool, &writer, &executor).await;
    assert!(clean, "single-caller cleanup did not drain");
    assert!(
        result.expect("real single caller failed"),
        "public process_next_item silently admitted extra prefix members"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn advance_prefix_lost_commit_ack_starts_no_producer_and_recovers_exact_ids() {
    let (recorded, _rows) = super::queue_turn_diagnostics_tests::claim_prefix_recorder();
    let scope = tracing::subscriber::set_default(recorded);
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(4).await;
    let result: Result<_> = async {
        let mut runner = Box::pin(executor.run_loop());
        first_commit(runner.as_mut(), &pool).await?;
        let committed = work(&pool, &runs).await?;
        drop(runner);
        barrier(&writer).await?;
        let no_owners = advance_ownership::prefix_test_claims(&executor)
            .all()
            .is_empty();
        let no_tasks = advance_ownership::prefix_test_task_count(&executor) == 0;
        let stopped = executor.shutdown_advances(Duration::from_secs(5)).await;
        recover_original_ids(&pool, &writer, &runs).await?;
        Ok(committed
            .iter()
            .all(|item| item.status == WorkItemStatus::Running && item.attempt_count == 1)
            && no_owners
            && no_tasks
            && stopped)
    }
    .await;
    let clean = close(&pool, &writer, &executor).await;
    drop(scope);
    assert!(clean, "lost-ACK cleanup did not drain");
    assert!(
        result.expect("real lost-ACK/recovery path failed"),
        "physical commit was confused with rollback or a producer/owner was orphaned"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn advance_prefix_post_ack_rejection_releases_only_unstarted_roots() {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(4).await;
    let result:Result<_>=async{
        let rejected=advance_ownership::PREFIX_REJECT_PREPARED.scope(true,executor.claim_next_runtime_prefix()).await;
        let correct_error=rejected.err().is_some_and(|error|error.to_string()=="Advance prefix handoff rejected after commit; no producer started and durable Running rows require recovery");
        barrier(&writer).await?;let committed=work(&pool,&runs).await?;
        let no_owners=advance_ownership::prefix_test_claims(&executor).all().is_empty();
        let no_tasks=advance_ownership::prefix_test_task_count(&executor)==0;
        let stopped=executor.shutdown_advances(Duration::from_secs(5)).await;
        recover_original_ids(&pool,&writer,&runs).await?;
        Ok(correct_error&&no_owners&&no_tasks&&stopped&&committed.iter().all(|item|item.status==WorkItemStatus::Running&&item.attempt_count==1))
    }.await;
    let clean = close(&pool, &writer, &executor).await;
    assert!(clean, "post-ACK rejection cleanup did not drain");
    assert!(
        result.expect("real rejection/recovery path failed"),
        "post-ACK rejection claimed rollback, started a producer or retained an unstarted root"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn advance_prefix_adopts_all_before_yield_and_shutdown_drains_every_root() {
    let (recorded, _rows) = super::queue_turn_diagnostics_tests::claim_prefix_recorder();
    let scope = tracing::subscriber::set_default(recorded);
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(4).await;
    let result: Result<_> = async {
        let mut runner = Box::pin(executor.run_loop());
        first_commit(runner.as_mut(), &pool).await?;
        let pending = poll_once(runner.as_mut()).is_pending();
        // spawn never synchronously polls the owned futures: inspect all actual
        // registrations in this same current-thread poll before yielding.
        let claims = advance_ownership::prefix_test_claims(&executor).all();
        let tracked = advance_ownership::prefix_test_task_count(&executor);
        let all_actual = claims.len() == 4
            && claims.iter().all(|claim| {
                runs.iter()
                    .any(|run| claim.owner.key().item_id == format!("advance-{run}"))
                    && !claim.owner.drained()
            });
        drop(runner);
        let drained = executor.shutdown_advances(Duration::from_secs(5)).await;
        barrier(&writer).await?;
        let all_drained = claims.iter().all(|claim| claim.owner.drained());
        let committed = work(&pool, &runs).await?;
        recover_original_ids(&pool, &writer, &runs).await?;
        Ok(pending
            && tracked == 4
            && all_actual
            && drained
            && all_drained
            && committed
                .iter()
                .all(|item| item.status == WorkItemStatus::Running && item.attempt_count == 1))
    }
    .await;
    let clean = close(&pool, &writer, &executor).await;
    drop(scope);
    assert!(clean, "adopt-all cleanup did not drain");
    assert!(
        result.expect("real adopt/shutdown/recovery path failed"),
        "not all four roots were adopted before yield or physically drained on shutdown"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn advance_prefix_stopped_during_admission_never_starts_eligible_invoke() {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let result:Result<_>=async{
        let run=runs[0];let stage=domain::ids::StageExecutionId::new();let now=chrono::Utc::now();
        sqlx::query("UPDATE runs SET current_state='provider' WHERE id=$1")
            .bind(run.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'provider','Provider','running',$3)")
            .bind(stage.to_string()).bind(run.to_string()).bind(now.to_rfc3339()).execute(&pool).await?;
        let invoke_id=uuid::Uuid::new_v4().to_string();
        let payload=serde_json::json!({"run_id":run,"stage_id":"provider","stage_execution_id":stage,
            "agent_id":"docs_guardian","provider":"gemini","model":"gemini-3.6-flash","prompt":"check docs",
            "task_name":"docs","task_inputs":[],"task_outputs":[],"declared_outputs":[],
            "requested_mcp_server_ids":[],"session_reuse_scope":null,"session_family_id":null,"worktree_write_enabled":false}).to_string();
        work_items::enqueue(&pool,&WorkItem{id:invoke_id.clone(),kind:WorkItemKind::InvokeAgent,
            payload_json:payload.clone(),status:WorkItemStatus::Pending,run_id:Some(run),stage_id:Some("provider".into()),
            created_at:now,scheduled_at:now,attempt_count:0,last_error:None}).await?;
        let eligible=has_capacity_eligible_pending_invoke_agent_for_start(&pool,&InvokeAgentCapacityConfig::unbounded()).await?;
        let(entered_tx,entered_rx)=tokio::sync::oneshot::channel();
        let(release_tx,release_rx)=tokio::sync::oneshot::channel();
        let copy=writer.clone();let holder=tokio::spawn(async move{
            copy.submit(class_a_operation("fixture.prefix_stop_holder",WriteLane::CriticalBarrier,"fixture.prefix_stop_holder"),move |_|async move{
                let _=entered_tx.send(());let _=release_rx.await;Ok(0)
            }).await
        });
        entered_rx.await.context("real writer holder did not begin")?;
        let mut front=Box::pin(executor.claim_next_runtime_prefix());let first_poll=poll_once(front.as_mut());
        let pending=first_poll.is_pending();
        let mut shutdown=Box::pin(executor.shutdown_advances(Duration::from_secs(5)));
        let stop_poll=poll_once(shutdown.as_mut());let stop_waited=stop_poll.is_pending();
        let _=release_tx.send(());let held=holder.await.context("holder task join failed")?;
        let returned=match first_poll{Poll::Ready(result)=>result,Poll::Pending=>front.await};
        let stopped=match stop_poll{Poll::Ready(result)=>result,Poll::Pending=>shutdown.await};
        barrier(&writer).await?;
        let retained=work_items::find_by_id(&pool,&invoke_id).await?.context("eligible invoke disappeared")?;
        let executions=db::repos::agent_executions::find_by_stage(&pool,stage).await?;
        let unchanged=retained.status==WorkItemStatus::Pending&&retained.attempt_count==0&&retained.payload_json==payload&&executions.is_empty();
        // A real positive consumer proves the same payload was claimable. This
        // creates metadata only; no ACP/provider execution is dispatched.
        let control=claim_next_invoke_agent_with_start(&pool).await?;
        let genuinely_claimable=control.is_some_and(|claim|claim.work_item_id==invoke_id);
        Ok(eligible&&pending&&stop_waited&&matches!(held,WriteResult::Committed)
            &&matches!(returned,Ok(None))&&stopped&&unchanged&&genuinely_claimable)
    }.await;
    let clean = close(&pool, &writer, &executor).await;
    assert!(clean, "admission-stop cleanup did not drain");
    assert!(
        result.expect("real eligible-invoke/stop fixture failed"),
        "AdmissionStopped entered provider fallback or the candidate was not genuinely eligible"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn advance_prefix_shutdown_retains_actual_unadopted_roots() {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(4).await;
    let result:Result<_>=async {
        let claims=advance_ownership::prefix_test_claims(&executor);
        let prepared=work_items::claim_noninvoke_prefix(&pool,&claims,||false).await?;
        let four=matches!(&prepared,work_items::NoninvokeClaimPrefix::Advance(members) if members.len()==4);
        let actual=claims.all();
        let held=actual.len()==4&&actual.iter().all(|claim|!claim.owner.drained());
        let no_tasks=advance_ownership::prefix_test_task_count(&executor)==0;
        let first=executor.shutdown_advances(Duration::from_secs(5)).await;
        // The test owns these actual returned roots; it releases its own tokens,
        // never a replacement's root or a live physical child's permit.
        drop(prepared);
        let second=executor.shutdown_advances(Duration::from_secs(5)).await;
        let drained=actual.iter().all(|claim|claim.owner.drained());
        barrier(&writer).await?;
        recover_original_ids(&pool,&writer,&runs).await?;
        Ok(four&&held&&no_tasks&&!first&&second&&drained)
    }.await;
    let clean = close(&pool, &writer, &executor).await;
    assert!(clean, "unadopted-root cleanup did not drain");
    assert!(
        result.expect("real held-root/recovery guard failed"),
        "shutdown reported success while actual root-only claims remained"
    );
}
