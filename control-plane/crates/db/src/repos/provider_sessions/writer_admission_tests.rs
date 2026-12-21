use super::*;
use anyhow::ensure;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug)]
enum Target { Insert, Lifecycle }

impl Target {
    fn operation(self) -> &'static str {
        match self {
            Self::Insert => "provider_sessions.insert_or_ignore",
            Self::Lifecycle => "provider_sessions.update_lifecycle_state",
        }
    }

    fn execute_context(self) -> &'static str {
        match self {
            Self::Insert => "provider_sessions: insert_or_ignore",
            Self::Lifecycle => "provider_sessions: update_lifecycle_state",
        }
    }

    async fn call(self, pool: &PgPool) -> Result<()> {
        match self {
            Self::Insert => insert_or_ignore(pool, "new", "new-run", Some("new-agent"), "claude").await,
            Self::Lifecycle => {
                ensure!(update_lifecycle_state(pool, "existing", "live").await?, "existing lifecycle row lost");
                Ok(())
            }
        }
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    path: std::path::PathBuf,
    pool: PgPool,
    writer: Option<Arc<crate::writer::DbWriter>>,
}

impl Fixture {
    async fn new(registered: bool) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("provider-session.sqlite");
        let pool = crate::pg_fixture::open(&format!("{}", path.display())).await?;
        sqlx::query("INSERT INTO ideas(id,title,body,status,created_at) VALUES('provider-fixture-idea','fixture','fixture','active','2026-01-01T00:00:00Z')").execute(&pool).await?;
        for run in ["original-run", "new-run", "conflicting-run"] {
            sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,'provider-fixture-idea','running','fixture','Fixture','/tmp/provider-writer-fixture','/tmp/provider-writer-fixture','2026-01-01T00:00:00Z')")
                .bind(run).execute(&pool).await?;
        }
        let writer = if registered {
            let writer = Arc::new(crate::writer::DbWriter::new(pool.clone()));
            crate::writer::register_shared_writer(&pool, writer.clone()).await?;
            Some(writer)
        } else {
            None
        };
        Ok(Self { _root: root, path, pool, writer })
    }

    async fn snapshot(&self) -> Result<String> {
        Ok(sqlx::query_scalar("SELECT COALESCE(json_agg(json_build_object('provider_session_id',provider_session_id,'run_id',run_id,'agent_execution_id',agent_execution_id,'provider',provider,'lifecycle_state',lifecycle_state,'process_id',process_id,'process_start_identity',process_start_identity,'process_fate',process_fate,'process_fate_updated_at',process_fate_updated_at,'created_at',created_at,'updated_at',updated_at) ORDER BY provider_session_id)::text,'[]') FROM provider_sessions")
            .fetch_one(&self.pool).await?)
    }

    async fn seed(&self) -> Result<()> {
        insert(&self.pool, "existing", "original-run", Some("original-agent"), "codex").await
    }

    async fn peer(&self) -> Result<PgPool> {
        crate::session_store::peer(&self.pool,1).await
    }

    async fn close(self) {
        if let Some(writer) = self.writer { writer.shutdown().await; }
        self.pool.close().await;
    }
}

struct ActorHold {
    release: Arc<Notify>,
    done: Arc<Notify>,
    writer: Arc<crate::writer::DbWriter>,
    task: tokio::task::JoinHandle<crate::write_class::WriteResult>,
}

impl ActorHold {
    async fn enter(writer: Arc<crate::writer::DbWriter>) -> Result<Self> {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let done = Arc::new(Notify::new());
        let worker_entered = entered.clone();
        let worker_release = release.clone();
        let worker_done = done.clone();
        let task_writer = writer.clone();
        let op = crate::writer::class_a_operation("provider_session_fixture.hold", crate::write_class::WriteLane::CriticalBarrier, "provider-session-fixture-hold");
        let task = tokio::spawn(async move {
            task_writer.submit(op, move |_pool| async move {
                worker_entered.notify_one();
                worker_release.notified().await;
                worker_done.notify_one();
                Ok(0)
            }).await
        });
        tokio::time::timeout(Duration::from_secs(2), entered.notified()).await?;
        Ok(Self { release, done, writer, task })
    }

    async fn finish(self) -> Result<()> {
        self.finish_inner(false).await
    }

    async fn finish_after_fixture_deadline(self) -> Result<()> {
        self.finish_inner(true).await
    }

    async fn finish_inner(self, allow_fixture_timeout: bool) -> Result<()> {
        self.release.notify_one();
        // The deadline case advances the fixture caller's identical default
        // deadline too. A timeout is not physical completion: wait for work
        // and the actual actor queue to drain before checking durable state.
        tokio::time::timeout(Duration::from_secs(2), self.done.notified()).await?;
        let result = self.task.await?;
        ensure!(matches!(result, crate::write_class::WriteResult::Committed)
            || (allow_fixture_timeout && matches!(result, crate::write_class::WriteResult::WriteTimeout)),
            "fixture actor hold failed: {result:?}");
        tokio::time::timeout(Duration::from_secs(2), async {
            while self.writer.heartbeat.snapshot().total_queued > 0 { tokio::task::yield_now().await; }
        }).await?;
        Ok(())
    }
}

async fn queued_or_finished(writer: &crate::writer::DbWriter, task: &tokio::task::JoinHandle<Result<()>>) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(2), async {
        while writer.heartbeat.snapshot().total_queued < 2 && !task.is_finished() {
            tokio::task::yield_now().await;
        }
    }).await?;
    Ok(())
}

#[tokio::test]
async fn provider_session_writer_required_for_file() -> Result<()> {
    let f = Fixture::new(false).await?;
    insert(&f.pool, "existing", "original-run", Some("original-agent"), "codex").await?;
    let before = f.snapshot().await?;
    let inserted = insert_or_ignore(&f.pool, "new", "new-run", None, "claude").await;
    let updated = update_lifecycle_state(&f.pool, "existing", "live").await;
    let after = f.snapshot().await?;
    let insert_ok = inserted.is_ok();
    let update_ok = updated.is_ok();
    f.close().await;
    ensure!(!insert_ok && !update_ok && before == after,
        "unregistered file writer admitted provider writes: insert_ok={insert_ok}, update_ok={update_ok}, durable_state_changed={}", before != after);
    Ok(())
}

#[tokio::test]
async fn provider_session_writer_preserves_exact_idempotent_rows() -> Result<()> {
    let f = Fixture::new(true).await?;
    insert_or_ignore(&f.pool, "existing", "original-run", Some("original-agent"), "codex").await?;
    let first = find_by_id(&f.pool, "existing").await?.context("new row missing")?;
    ensure!(first.lifecycle_state == "registered" && first.process_fate == "running"
        && first.created_at == first.updated_at && chrono::DateTime::parse_from_rfc3339(&first.created_at).is_ok());
    sqlx::query("UPDATE provider_sessions SET lifecycle_state='orphan_settled',process_id=1234,process_start_identity='owned-fixture-birth',process_fate='identity_ambiguous',process_fate_updated_at='2026-01-02T00:00:00Z' WHERE provider_session_id='existing'")
        .execute(&f.pool).await?;
    let before = f.snapshot().await?;
    insert_or_ignore(&f.pool, "existing", "original-run", Some("other-turn"), "codex").await?;
    ensure!(f.snapshot().await? == before, "reuse overwrote the original session");
    for (run, agent, provider) in [("conflicting-run", None, "codex"), ("original-run", Some("different-agent"), "claude")] {
        let rejected = insert_or_ignore(&f.pool, "existing", run, agent, provider).await.unwrap_err();
        ensure!(rejected.to_string().contains("provider_session_owner_mismatch"));
        ensure!(f.snapshot().await? == before, "ignored registration overwrote retained provider authority");
    }
    let peer = f.peer().await?;
    let retained = find_by_id(&peer, "existing").await?.context("successful registration not durable")?;
    ensure!(retained.run_id == "original-run" && retained.agent_execution_id.as_deref() == Some("original-agent")
        && retained.provider == "codex" && retained.process_fate == "identity_ambiguous"
        && retained.lifecycle_state == "orphan_settled");
    peer.close().await;
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn provider_session_writer_lifecycle_and_legacy_memory() -> Result<()> {
    let f = Fixture::new(true).await?;
    f.seed().await?;
    ensure!(!update_lifecycle_state(&f.pool, "missing", "live").await?);
    ensure!(update_lifecycle_state(&f.pool, "existing", "live").await?);
    ensure!(update_lifecycle_state(&f.pool, "existing", "live").await?);
    let peer = f.peer().await?;
    let row = find_by_id(&peer, "existing").await?.context("committed lifecycle not readable")?;
    ensure!(row.lifecycle_state == "live" && row.provider == "codex" && row.run_id == "original-run"
        && row.agent_execution_id.as_deref() == Some("original-agent") && row.process_fate == "running");
    peer.close().await;
    f.close().await;

    let memory = crate::pg_fixture::registered("").await?;
    sqlx::query("INSERT INTO ideas(id,title,body,status,created_at) VALUES('memory-idea','fixture','fixture','active','2026-01-01T00:00:00Z')").execute(&memory).await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES('memory-run','memory-idea','running','fixture','Fixture','/tmp/provider-writer-fixture','/tmp/provider-writer-fixture','2026-01-01T00:00:00Z')").execute(&memory).await?;
    ensure!(crate::writer::shared_writer_for(&memory).await.is_some());
    insert_or_ignore(&memory, "memory-session", "memory-run", None, "gemini").await?;
    ensure!(update_lifecycle_state(&memory, "memory-session", "live").await?);
    ensure!(find_by_id(&memory, "memory-session").await?.unwrap().lifecycle_state == "live");
    memory.close().await;
    Ok(())
}

#[tokio::test]
async fn provider_session_writer_serializes_with_registered_actor() -> Result<()> {
    for target in [Target::Insert, Target::Lifecycle] {
        let f = Fixture::new(true).await?;
        f.seed().await?;
        let before = f.snapshot().await?;
        let writer = f.writer.as_ref().unwrap().clone();
        // This actor work deliberately holds no table lock: only actual lane
        // admission can prevent a competing raw producer from writing here.
        let hold = ActorHold::enter(writer.clone()).await?;
        let pool = f.pool.clone();
        let task = tokio::spawn(async move { target.call(&pool).await });
        queued_or_finished(&writer, &task).await?;
        let admitted = writer.heartbeat.snapshot().total_queued >= 2 && !task.is_finished();
        let held = f.snapshot().await? == before;
        hold.finish().await?;
        task.await??;
        ensure!(admitted && held, "{target:?} bypassed the registered actor");
        let peer = f.peer().await?;
        ensure!(match target { Target::Insert => find_by_id(&peer, "new").await?.is_some(), Target::Lifecycle => find_by_id(&peer, "existing").await?.unwrap().lifecycle_state == "live" });
        peer.close().await;
        f.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn provider_session_writer_preserves_execute_and_commit_failures() -> Result<()> {
    for target in [Target::Insert, Target::Lifecycle] {
        let f = Fixture::new(true).await?;
        f.seed().await?;
        let before = f.snapshot().await?;
        let verb = match target { Target::Insert => "INSERT", Target::Lifecycle => "UPDATE" };
        let fault=crate::pg_fixture::WriteProbe::install(&f.pool,"provider_sessions",verb,
            "true","RAISE EXCEPTION 'owned_provider_execute_failure'").await?;
        let error = target.call(&f.pool).await.expect_err("SQL execute failure reported success");
        ensure!(error.to_string() == target.execute_context(), "execute error context changed: {error:#}");
        ensure!(matches!(error.downcast_ref::<sqlx::Error>(), Some(sqlx::Error::Database(db)) if db.message().contains("owned_provider_execute_failure")), "original SQLx execute error lost: {error:#}");
        ensure!(f.snapshot().await? == before);
        fault.remove().await?;
        let deferred=crate::pg_fixture::WriteProbe::at_commit(&f.pool,"provider_sessions",verb,
           "true","INSERT INTO @log@(entry) VALUES('pending'); RAISE EXCEPTION 'owned_provider_commit_failure' USING ERRCODE='23503'",true).await?;
        let error = target.call(&f.pool).await.expect_err("failed COMMIT reported success");
        ensure!(error.to_string() == format!("commit {}", target.execute_context()), "wrong commit failure context: {error:#}");
        ensure!(f.snapshot().await? == before, "failed COMMIT changed authority");
        ensure!(deferred.entries().await?.is_empty(),"failed COMMIT leaked a partial write");
        deferred.remove().await?;
        target.call(&f.pool).await?;
        f.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn provider_session_writer_shutdown_and_cancellation_fail_closed() -> Result<()> {
    let f = Fixture::new(true).await?;
    f.seed().await?;
    let before = f.snapshot().await?;
    for target in [Target::Insert, Target::Lifecycle] {
        // Test actual abandonment after admission. The existing generic token
        // helper does not promise rejection of a pre-cancelled scoped token;
        // AdvanceRun owner cancellation is exercised separately below.
        let writer = f.writer.as_ref().unwrap().clone();
        let hold = ActorHold::enter(writer.clone()).await?;
        let pool = f.pool.clone();
        let task = tokio::spawn(async move { target.call(&pool).await });
        queued_or_finished(&writer, &task).await?;
        let admitted = writer.heartbeat.snapshot().total_queued >= 2 && !task.is_finished();
        task.abort();
        ensure!(task.await.expect_err("queued caller unexpectedly completed").is_cancelled());
        hold.finish().await?;
        ensure!(admitted, "provider call bypassed lane before abandonment");
        ensure!(f.snapshot().await? == before);
    }
    f.writer.as_ref().unwrap().shutdown().await;
    for target in [Target::Insert, Target::Lifecycle] {
        ensure!(!crate::writer::SHUTDOWN_ADMITTED_OPERATIONS.contains(&target.operation()));
        let error = target.call(&f.pool).await.expect_err("shutdown provider writer succeeded");
        ensure!(format!("{error:#}").contains("shutdown_admission_denied"), "wrong shutdown error: {error:#}");
        ensure!(f.snapshot().await? == before);
    }
    f.close().await;
    Ok(())
}

#[tokio::test]
async fn provider_session_writer_default_deadline_keeps_rows_unchanged() -> Result<()> {
    for target in [Target::Insert, Target::Lifecycle] {
        let f = Fixture::new(true).await?;
        f.seed().await?;
        let before = f.snapshot().await?;
        let writer = f.writer.as_ref().unwrap().clone();
        let hold = ActorHold::enter(writer.clone()).await?;
        let pool = f.pool.clone();
        let task = tokio::spawn(async move { target.call(&pool).await });
        // Bound the admission wait before pausing time. A bypass into
        // PostgreSQL would otherwise wait indefinitely on the held lane.
        queued_or_finished(&writer, &task).await?;
        ensure!(!task.is_finished() && writer.heartbeat.snapshot().total_queued >= 2);
        tokio::time::pause();
        let deadline = crate::writer::repository_transaction_operation(target.operation()).deadline;
        tokio::time::advance(deadline + Duration::from_millis(1)).await;
        let error = task.await?.expect_err("default queued deadline reported success");
        let matched = matches!(error.downcast_ref::<crate::writer::QueuedTransactionDeadline>(), Some(crate::writer::QueuedTransactionDeadline::BeforeBegin { context }) if *context == target.operation());
        tokio::time::resume();
        hold.finish_after_fixture_deadline().await?;
        ensure!(matched, "wrong default deadline error: {error:#}");
        ensure!(f.snapshot().await? == before);
        f.close().await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_session_writer_caller_drop_retains_physical_owner() -> Result<()> {
    for target in [Target::Insert, Target::Lifecycle] {
        let f = Fixture::new(true).await?;
        f.seed().await?;
        let before = f.snapshot().await?;
        let run = domain::ids::RunId::new();
        sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,created_at,scheduled_at,attempt_count) VALUES('provider-owner','advance_run',$1,'pending','2020-01-01T00:00:00Z','2020-01-01T00:00:00Z',0)")
            .bind(serde_json::json!({"run_id": run}).to_string()).execute(&f.pool).await?;
        let claims = crate::writer::owner::AdvanceClaims::default();
        let item = claims.capture(crate::repos::work_items::claim_next_non_invoke(&f.pool)).await?.context("advance owner claim missing")?;
        let claim = claims.find(&item.id, item.attempt_count).context("advance owner absent")?;
        let root_permit = claim.take_root();
        // Observe an actual stalled PostgreSQL transaction, including the
        // physical interval after cancellation of the submitting future.
        let mut barrier = f.pool.begin().await?;
        let pid:i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *barrier).await?;
        let id = crate::session_store::get(&f.pool).context("no owner")?.id.clone();
        crate::session_store::backup::lock(&mut barrier,&id).await?;
        let owner = claim.owner.clone();
        let pool = f.pool.clone();
        let task = tokio::spawn(async move { owner.scope(target.call(&pool)).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let active:bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                     AND pid<>$1 AND $1=ANY(pg_blocking_pids(pid)))")
                    .bind(pid).fetch_one(&f.pool).await?;
                if active {return anyhow::Ok(());}
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await??;
        task.abort();
        ensure!(task.await.expect_err("caller unexpectedly completed").is_cancelled());
        drop(root_permit);
        let retained = !claim.owner.drained();
        barrier.rollback().await?;
        tokio::time::timeout(Duration::from_secs(2), claim.owner.wait_drained()).await?;
        ensure!(retained, "caller drop released a physically active {target:?} producer");
        ensure!(f.snapshot().await? == before, "aborted before-begin caller wrote authority");
        claim.owner.cancel();
        let error = claim.owner.scope(target.call(&f.pool)).await.expect_err("cancelled AdvanceRun owner wrote provider authority");
        ensure!(format!("{error:#}").contains("worker dropped before begin"), "unexpected cancelled owner: {error:#}");
        claim.owner.wait_drained().await;
        claims.remove(claim.owner.key());
        ensure!(f.snapshot().await? == before);
        f.close().await;
    }
    Ok(())
}
