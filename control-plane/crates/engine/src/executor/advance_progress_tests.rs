use super::*;

pub(super) async fn fixture(
    count: usize,
) -> (
    tempfile::TempDir,
    PgPool,
    Arc<DbWriter>,
    Arc<BackgroundExecutor>,
    Vec<RunId>,
) {
    let root = tempfile::tempdir().unwrap();
    let pool = crate::pg_fixture::open("").await.unwrap();
    let writer = Arc::new(DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer.clone())
        .await
        .unwrap();
    let events = crate::event_bus::new_bus(64);
    let queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(
        pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let executor = Arc::new(BackgroundExecutor::new(
        pool.clone(),
        queue.clone(),
        orchestrator,
        Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    ));
    let mut runs = Vec::new();
    for i in 0..count {
        let run = loop {
            let candidate = RunId::new();
            if runs.first().is_none_or(|first: &RunId| {
                first.inner().as_bytes()[0] % 64 != candidate.inner().as_bytes()[0] % 64
            }) {
                break candidate;
            }
        };
        runs.push(run);
        let idea = domain::ids::IdeaId::new().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Advance','Advance',$2)",
        )
        .bind(&idea)
        .bind(&now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,chainworks_meta_root) VALUES ($1,$2,'running','advance','Advance',$3,$4,$5,$6)")
            .bind(run.to_string()).bind(idea).bind(root.path().to_str().unwrap())
            .bind(root.path().join(format!("artifacts-{i}")).to_str().unwrap()).bind(&now)
            .bind((i == 0).then(|| root.path().join("meta").display().to_string()))
            .execute(&pool).await.unwrap();
        // A terminal failed stage has a real native domain effect: advancing
        // its active run must mark that run failed before refreshing projections.
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'failed-stage','Failed stage','failed',$3)")
            .bind(domain::ids::StageExecutionId::new().to_string()).bind(run.to_string())
            .bind(&now).execute(&pool).await.unwrap();
        queue
            .enqueue_with_id(
                format!("advance-{run}"),
                WorkItemKind::AdvanceRun,
                Some(run),
                None,
                serde_json::json!({"run_id":run}),
            )
            .await
            .unwrap();
    }
    sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z'")
        .execute(&pool)
        .await
        .unwrap();
    (root, pool, writer, executor, runs)
}

/// Lock the run's durable progress row from another database session. Its
/// advance commits the domain change first and then waits for this row, outside
/// the writer lane. Aborting the returned task rolls the lock back.
pub(super) async fn hold_checkpoint_export(run: RunId) -> tokio::task::JoinHandle<()> {
    let mut held = crate::pg_fixture::server().await.unwrap().begin().await.unwrap();
    let locked = sqlx::query(
        "INSERT INTO public.run_progress AS p(store_id,run_id,revision,run_status,published_at)
         SELECT store_id,identity,1,facts->>'status','fixture' FROM public.publication_guards
         WHERE relation='control_runs' AND identity=$1
         ON CONFLICT(store_id,run_id) DO UPDATE SET revision=p.revision",
    )
    .bind(run.to_string())
    .execute(&mut *held)
    .await
    .unwrap();
    assert_eq!(locked.rows_affected(), 1, "the run must have one progress row to hold");
    tokio::spawn(async move {
        let _held = held;
        std::future::pending().await
    })
}

pub(super) async fn wait_for_checkpoint(pool: &PgPool, run: RunId) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let pending: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM runs r JOIN work_items w ON w.run_id = r.id
                 WHERE r.id = $1 AND r.status = 'failed' AND w.kind = 'advance_run'
                   AND w.status = 'running')",
            )
            .bind(run.to_string())
            .fetch_one(pool)
            .await
            .unwrap();
            if pending {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the running owner must commit its domain change and then wait for the checkpoint");
}

async fn wait_for_completion(pool: &PgPool, id: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let item = work_items::find_by_id(pool, id).await.unwrap().unwrap();
            assert_ne!(
                item.status,
                WorkItemStatus::Failed,
                "{id} failed: {:?}",
                item.last_error
            );
            if item.status == WorkItemStatus::Completed {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the native work item must finish");
}

#[tokio::test]
async fn native_advance_loop_claims_another_run_while_first_waits_for_checkpoint() {
    let (_root, pool, writer, executor, runs) = fixture(2).await;
    let first = runs[0];
    let unrelated = runs[1];
    // A run with published progress may retry a delayed publication.
    projections::publish_run_progress(&pool, first).await.unwrap();
    let holder = hold_checkpoint_export(first).await;
    // The global rollup is deliberately unavailable throughout both advances.
    let _reject_derived_flush=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","UPDATE",
        "NEW.relation='control_runtime_health_summary'","RAISE EXCEPTION 'derived flush unavailable'").await.unwrap();
    let same_run = format!("next-{first}");
    executor
        .work_queue
        .enqueue_with_id(
            same_run.clone(),
            WorkItemKind::AdvanceRun,
            Some(first),
            None,
            serde_json::json!({"run_id":first}),
        )
        .await
        .unwrap();
    sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1")
        .bind(&same_run)
        .execute(&pool)
        .await
        .unwrap();
    let runner = {
        let executor = executor.clone();
        tokio::spawn(async move { executor.run_loop().await })
    };
    wait_for_checkpoint(&pool, first).await;
    wait_for_completion(&pool, &format!("advance-{unrelated}")).await;
    let status: String = sqlx::query_scalar("SELECT status FROM runs WHERE id=$1")
        .bind(unrelated.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "failed");
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projection_invalidation_log
        WHERE projection_name='runtime_health_summary' AND is_consumed=0)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        pending,
        "native completion must leave the derived rollup replayable"
    );
    let next = work_items::find_by_id(&pool, &same_run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (next.status, next.attempt_count),
        (WorkItemStatus::Pending, 0)
    );
    holder.abort();
    let _ = holder.await;
    wait_for_completion(&pool, &format!("advance-{first}")).await;
    wait_for_completion(&pool, &same_run).await;
    runner.abort();
    let _ = runner.await;
    writer.shutdown().await;
}

#[tokio::test]
async fn native_advance_watchdog_cannot_requeue_a_live_checkpoint_owner() {
    watchdog_cannot_release(false).await;
}

#[tokio::test]
async fn native_advance_watchdog_cannot_requeue_process_next_item_owner() {
    watchdog_cannot_release(true).await;
}

async fn watchdog_cannot_release(process_next: bool) {
    let (_root, pool, writer, executor, runs) = fixture(1).await;
    let run = runs[0];
    let id = format!("advance-{run}");
    projections::publish_run_progress(&pool, run).await.unwrap();
    let holder = hold_checkpoint_export(run).await;
    let runner = {
        let executor = executor.clone();
        tokio::spawn(async move {
            if process_next {
                executor.process_next_item().await.unwrap();
            } else {
                executor.run_loop().await;
            }
        })
    };
    wait_for_checkpoint(&pool, run).await;
    let requeued = work_items::requeue_stale_running_advance_items(
        &pool,
        chrono::Utc::now() + chrono::Duration::seconds(600),
        chrono::Utc::now() - chrono::Duration::seconds(3),
        "watchdog_stale_advance_run",
    )
    .await
    .unwrap();
    assert_eq!(
        requeued, 0,
        "the native attempt still owns a mandatory checkpoint"
    );
    assert!(executor.work_queue.claim_next().await.unwrap().is_none());
    let held = work_items::find_by_id(&pool, &id).await.unwrap().unwrap();
    assert_eq!(
        (held.status, held.attempt_count),
        (WorkItemStatus::Running, 1)
    );
    holder.abort();
    let _ = holder.await;
    wait_for_completion(&pool, &id).await;
    let complete = work_items::find_by_id(&pool, &id).await.unwrap().unwrap();
    assert_eq!(complete.attempt_count, 1);
    runner.abort();
    let _ = runner.await;
    writer.shutdown().await;
}
