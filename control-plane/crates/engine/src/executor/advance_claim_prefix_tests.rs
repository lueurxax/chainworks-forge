#![cfg(test)]

use super::*;
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering},
    task::{Context as TaskContext, Wake, Waker},
};
use tracing::{Event, Metadata, Subscriber};

const FOURTH_CAS_FAULT: &str = "advance_claim_prefix_fourth_cas_fault";

#[derive(Clone, Debug)]
struct WorkSnapshot {
    id: String,
    status: WorkItemStatus,
    attempt: i64,
    payload: String,
    last_error: Option<String>,
}

struct Fixture {
    _root: tempfile::TempDir,
    pool: PgPool,
    reader: PgPool,
    writer: Arc<DbWriter>,
    runs: [RunId; 4],
    ids: [String; 4],
    payloads: [String; 4],
}

impl Fixture {
    async fn open() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("advance-prefix.sqlite");
        let pool = crate::pg_fixture::open(&format!("{}", file.display())).await?;
        let reader = pool.options().clone().max_connections(1)
            .connect_with((*pool.connect_options()).clone().options([("default_transaction_read_only","on")])).await?;
        let writer = Arc::new(DbWriter::new(pool.clone()));
        if let Err(error) = db::writer::register_shared_writer(&pool, writer.clone()).await {
            writer.shutdown().await;
            reader.close().await;
            pool.close().await;
            return Err(error);
        }
        let runs = std::array::from_fn(|_| RunId::new());
        let ids = std::array::from_fn(|_| uuid::Uuid::new_v4().to_string());
        let payloads = std::array::from_fn(|i| serde_json::json!({"run_id": runs[i]}).to_string());
        Ok(Self {
            _root: root,
            pool,
            reader,
            writer,
            runs,
            ids,
            payloads,
        })
    }

    async fn seed(&self) -> Result<()> {
        // The existing native progress fixture uses the same real domain path:
        // a terminal failed stage makes AdvanceRun fail its still-running Run.
        // No provider, synthetic retry authority or future compiler API is used.
        // One actual seed-time sample makes the FIFO tie use original rowid,
        // without changing the production clock or manufacturing a due date.
        let now = chrono::Utc::now();
        for i in 0..4 {
            let idea = domain::ids::IdeaId::new().to_string();
            sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'Advance prefix','Advance prefix',$2)")
                .bind(&idea).bind(now.to_rfc3339()).execute(&self.pool).await?;
            sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES ($1,$2,'running','advance-prefix','Advance prefix',$3,$4,$5)")
                .bind(self.runs[i].to_string()).bind(idea)
                .bind(self._root.path().to_str().context("fixture path is not UTF8")?)
                .bind(self._root.path().join(format!("artifacts-{i}")).to_str().context("artifact path is not UTF8")?)
                .bind(now.to_rfc3339()).execute(&self.pool).await?;
            sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'failed-stage','Failed stage','failed',$3)")
                .bind(domain::ids::StageExecutionId::new().to_string())
                .bind(self.runs[i].to_string()).bind(now.to_rfc3339())
                .execute(&self.pool).await?;
            work_items::enqueue(
                &self.pool,
                &WorkItem {
                    id: self.ids[i].clone(),
                    kind: WorkItemKind::AdvanceRun,
                    payload_json: self.payloads[i].clone(),
                    status: WorkItemStatus::Pending,
                    run_id: Some(self.runs[i]),
                    stage_id: None,
                    created_at: now,
                    scheduled_at: now,
                    attempt_count: 0,
                    last_error: None,
                },
            )
            .await?;
        }
        Ok(())
    }

    fn executor(&self) -> Arc<BackgroundExecutor> {
        let events = crate::event_bus::new_bus(64);
        let queue = WorkQueue::new(self.pool.clone());
        let orchestrator = Arc::new(Orchestrator::new_with_db_writer(
            self.pool.clone(),
            events.clone(),
            queue.clone(),
            self.writer.clone(),
        ));
        Arc::new(BackgroundExecutor::new(
            self.pool.clone(),
            queue,
            orchestrator,
            Arc::new(AcpRuntimeManager::new_with_adapters(vec![])),
            events,
        ))
    }

    async fn snapshot(&self) -> Result<Vec<WorkSnapshot>> {
        // One independent read-only statement is the durable snapshot. It
        // cannot inspect an uncommitted canonical writer connection.
        let rows = sqlx::query_as::<_, (String, String, i64, String, Option<String>)>(
            "SELECT id,status,attempt_count,payload_json,last_error FROM work_items WHERE id IN ($1,$2,$3,$4) ORDER BY rowid ASC",
        ).bind(&self.ids[0]).bind(&self.ids[1]).bind(&self.ids[2]).bind(&self.ids[3])
            .fetch_all(&self.reader).await?;
        anyhow::ensure!(
            rows.len() == 4,
            "the four real queue rows were not preserved"
        );
        rows.into_iter()
            .map(|(id, status, attempt, payload, last_error)| {
                Ok(WorkSnapshot {
                    id,
                    status: status.parse().map_err(anyhow::Error::msg)?,
                    attempt,
                    payload,
                    last_error,
                })
            })
            .collect()
    }

    async fn physical_barrier(&self) -> Result<()> {
        let result = self
            .writer
            .submit(
                db::writer::class_a_operation(
                    "fixture.advance_prefix_barrier",
                    db::write_class::WriteLane::CriticalBarrier,
                    "fixture.advance_prefix_barrier",
                ),
                |_| async { Ok(0) },
            )
            .await;
        anyhow::ensure!(
            matches!(result, db::write_class::WriteResult::Committed),
            "the original canonical writer did not physically drain"
        );
        Ok(())
    }

    async fn install_and_verify_fourth_fault(&self) -> Result<crate::pg_fixture::WriteProbe> {
        let probe=crate::pg_fixture::WriteProbe::keyed(&self.pool,"work_items","UPDATE",
            "OLD.id='@key@' AND OLD.status='pending' AND NEW.status='running'",
            "RAISE EXCEPTION 'advance_claim_prefix_fourth_cas_fault'",false,self.ids[3].parse()?).await?;
        let mut tx = db::writer::begin_registered_immediate_transaction(
            &self.pool,
            db::writer::class_a_operation(
                "fixture.advance_prefix_fault_probe",
                db::write_class::WriteLane::CriticalBarrier,
                "fixture.advance_prefix_fault_probe",
            ),
            "fixture.advance_prefix_fault_probe",
        )
        .await?;
        // This is the original CAS statement and binds. It proves fixture
        // injection separately; it is not represented as the real loop error.
        let injection = sqlx::query("UPDATE work_items SET status = $1, started_at = $2, attempt_count = attempt_count + 1 WHERE id = $3 AND status = $4")
            .bind(WorkItemStatus::Running.to_string()).bind(chrono::Utc::now().to_rfc3339())
            .bind(&self.ids[3]).bind(WorkItemStatus::Pending.to_string())
            .execute(&mut **tx).await;
        tx.rollback().await?;
        anyhow::ensure!(
            injection
                .as_ref()
                .err()
                .is_some_and(|error| error.to_string().contains(FOURTH_CAS_FAULT)),
            "the exact fourth-CAS trigger did not cause the expected fixture failure"
        );
        let rows = self.snapshot().await?;
        anyhow::ensure!(
            rows.iter()
                .all(|row| row.status == WorkItemStatus::Pending && row.attempt == 0),
            "the rolled-back injection probe changed real queue rows"
        );
        Ok(probe)
    }

    async fn final_domain_outcomes(&self) -> Result<bool> {
        let rows = self.snapshot().await?;
        let queue_ok = rows.iter().enumerate().all(|(i, row)| {
            row.id == self.ids[i]
                && row.status == WorkItemStatus::Completed
                && row.attempt == 1
                && row.payload == self.payloads[i]
                && row.last_error.is_none()
        });
        let mut runs_ok = true;
        for run in self.runs {
            let status: String = sqlx::query_scalar("SELECT status FROM runs WHERE id=$1")
                .bind(run.to_string())
                .fetch_one(&self.reader)
                .await?;
            runs_ok &= status == "failed";
        }
        Ok(queue_ok && runs_ok)
    }

    async fn close(&self) {
        self.writer.shutdown().await;
        self.reader.close().await;
        self.pool.close().await;
    }
}

#[derive(Default)]
struct ClaimErrors {
    all: AtomicUsize,
    expected_context: AtomicUsize,
}
struct ErrorFields {
    message: bool,
    context: bool,
}
impl tracing::field::Visit for ErrorFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if matches!(field.name(), "message" | "error") {
            self.record_str(field, &format!("{value:?}"));
        }
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = value == "Error claiming next work item";
        }
        if field.name() == "error" {
            self.context = value == "mark work item running";
        }
    }
}
struct Observed<S> {
    writer: S,
    errors: Arc<ClaimErrors>,
}
impl<S: Subscriber> Subscriber for Observed<S> {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.writer.enabled(metadata) || metadata.target() == "engine::executor"
    }
    fn new_span(&self, attrs: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        self.writer.new_span(attrs)
    }
    fn record(&self, id: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        self.writer.record(id, values);
    }
    fn record_follows_from(&self, span: &tracing::span::Id, follows: &tracing::span::Id) {
        self.writer.record_follows_from(span, follows);
    }
    fn event(&self, event: &Event<'_>) {
        self.writer.event(event);
        if event.metadata().target() == "engine::executor" {
            let mut fields = ErrorFields {
                message: false,
                context: false,
            };
            event.record(&mut fields);
            if fields.message {
                self.errors.all.fetch_add(1, Ordering::SeqCst);
                if fields.context {
                    self.errors.expected_context.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }
    fn enter(&self, id: &tracing::span::Id) {
        self.writer.enter(id);
    }
    fn exit(&self, id: &tracing::span::Id) {
        self.writer.exit(id);
    }
}

struct NoopWake;
impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}
struct Runner<'a> {
    future: Pin<Box<dyn Future<Output = ()> + 'a>>,
    completed: bool,
}
impl Runner<'_> {
    fn tick(&mut self) -> Result<()> {
        anyhow::ensure!(
            !self.completed,
            "the real run_loop unexpectedly already ended"
        );
        let waker = Waker::from(Arc::new(NoopWake));
        if self
            .future
            .as_mut()
            .poll(&mut TaskContext::from_waker(&waker))
            .is_ready()
        {
            self.completed = true;
            anyhow::bail!("the real run_loop ended before fixture shutdown");
        }
        Ok(())
    }
}

async fn drive_until_completed(fixture: &Fixture, runner: &mut Runner<'_>) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if fixture
                .snapshot()
                .await?
                .iter()
                .all(|row| row.status == WorkItemStatus::Completed)
            {
                return Ok(());
            }
            runner.tick()?;
            tokio::task::yield_now().await;
        }
    })
    .await
    .context("the four real AdvanceRun outcomes did not complete")?
}

async fn stop_and_drain(executor: &Arc<BackgroundExecutor>, runner: &mut Runner<'_>) -> Result<()> {
    let mut stop = Box::pin(executor.shutdown_advances(Duration::from_secs(5)));
    let drained = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                drained = &mut stop => return drained,
                _ = runner.future.as_mut(), if !runner.completed => { runner.completed = true; }
            }
        }
    })
    .await
    .context("actual owner shutdown did not finish")?;
    if !runner.completed {
        tokio::time::timeout(Duration::from_secs(5), runner.future.as_mut())
            .await
            .context("actual run_loop did not stop")?;
        runner.completed = true;
    }
    anyhow::ensure!(
        drained,
        "actual physical Advance owners remained during shutdown"
    );
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn advance_claim_prefix_first_durable_unit_admits_four_exact_runs() {
    let (writer_recorder, rows) = super::queue_turn_diagnostics_tests::claim_prefix_recorder();
    let errors = Arc::new(ClaimErrors::default());
    let scope = tracing::subscriber::set_default(Observed {
        writer: writer_recorder,
        errors: errors.clone(),
    });
    let fixture = Fixture::open()
        .await
        .expect("could not open private durable fixture");
    let executor = fixture.executor();
    let mut runner = Runner {
        future: Box::pin(executor.run_loop()),
        completed: false,
    };
    let observation: Result<_> = async {
        fixture.seed().await?;
        let (commits, executions) = super::advance_claim_prefix_guards::first_commit(
            runner.future.as_mut(), &fixture.pool,
        ).await?;
        let first = fixture.snapshot().await?;
        anyhow::ensure!(
            commits > 0 && executions > 0,
            "claim observer did not capture positive real work"
        );
        anyhow::ensure!(
            first
                .iter()
                .any(|row| row.status == WorkItemStatus::Running && row.attempt == 1),
            "the recorded first commit was not a durable nonempty claim"
        );
        drive_until_completed(&fixture, &mut runner).await?;
        Ok((first, commits, executions))
    }
    .await;
    let cleanup = stop_and_drain(&executor, &mut runner).await;
    drop(runner);
    let physical = fixture.physical_barrier().await;
    let exact_outcomes = fixture.final_domain_outcomes().await;
    let captured = rows();
    fixture.close().await;
    drop(scope);
    cleanup.expect("real owner/run_loop cleanup failed");
    physical.expect("canonical writer did not drain before cleanup");
    assert!(
        captured
            .iter()
            .all(|row| !row.contains_key("_forbidden_field_count")),
        "diagnostic privacy guard failed"
    );
    assert_eq!(
        errors.all.load(Ordering::SeqCst),
        0,
        "actual run_loop failed before the contract oracle"
    );
    assert!(
        exact_outcomes.expect("domain readback failed"),
        "real exact queue/run outcomes changed"
    );
    let (first, commits, executions) =
        observation.expect("first durable-unit readiness/normal processing failed");
    assert!(commits == 1 && executions == 1 && first.iter().enumerate().all(|(i, row)| {
        row.id == fixture.ids[i] && row.status == WorkItemStatus::Running && row.attempt == 1
            && row.payload == fixture.payloads[i] && row.last_error.is_none()
    }), "advance_claim_prefix_first_commit_left_partial_visibility: commits={commits}, executions={executions}, first={first:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn advance_claim_prefix_fourth_cas_failure_rolls_back_every_row() {
    let (writer_recorder, rows) = super::queue_turn_diagnostics_tests::claim_prefix_recorder();
    let errors = Arc::new(ClaimErrors::default());
    let scope = tracing::subscriber::set_default(Observed {
        writer: writer_recorder,
        errors: errors.clone(),
    });
    let fixture = Fixture::open()
        .await
        .expect("could not open private durable fixture");
    let executor = fixture.executor();
    let mut runner = Runner {
        future: Box::pin(executor.run_loop()),
        completed: false,
    };
    let mut trigger=None;
    let readiness: Result<()> = async {
        fixture.seed().await?;
        trigger=Some(fixture.install_and_verify_fourth_fault().await?);
        tokio::time::timeout(Duration::from_secs(30), async {
            while errors.all.load(Ordering::SeqCst) == 0 {
                runner.tick()?;
                tokio::task::yield_now().await;
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("the real loop never reached the fourth-CAS fault")??;
        // The error is observed in the real caller. Do not poll it again into
        // a new turn while already-started physical owners finish normally.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let current = fixture.snapshot().await?;
                if current
                    .iter()
                    .all(|row| row.attempt == 0 || row.status == WorkItemStatus::Completed)
                {
                    return Ok::<(), anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .context("the old successfully started prefix did not physically finish")??;
        Ok(())
    }
    .await;
    let cleanup = stop_and_drain(&executor, &mut runner).await;
    drop(runner);
    let physical = fixture.physical_barrier().await;
    let failed_snapshot = fixture.snapshot().await;
    let fault_removed=if let Some(probe)=trigger { probe.remove().await } else {Ok(())};
    // A real fresh executor models ordinary restart after the fault is removed.
    // Completed old rows stay untouched; pending rows retain their exact IDs.
    let recovery_executor = fixture.executor();
    let mut recovery = Runner {
        future: Box::pin(recovery_executor.run_loop()),
        completed: false,
    };
    let recovered = drive_until_completed(&fixture, &mut recovery).await;
    let recovery_cleanup = stop_and_drain(&recovery_executor, &mut recovery).await;
    drop(recovery);
    let recovery_physical = fixture.physical_barrier().await;
    let exact_outcomes = fixture.final_domain_outcomes().await;
    let captured = rows();
    fixture.close().await;
    drop(scope);
    readiness.expect("fourth-CAS injection or actual-loop readiness failed");
    cleanup.expect("faulted real owner/run_loop cleanup failed");
    physical.expect("faulted canonical writer did not physically drain");
    fault_removed.expect("could not remove fixture trigger");
    recovered.expect("ordinary real queue recovery did not finish");
    recovery_cleanup.expect("recovery owner/run_loop cleanup failed");
    recovery_physical.expect("recovery canonical writer did not physically drain");
    assert!(
        captured
            .iter()
            .all(|row| !row.contains_key("_forbidden_field_count")),
        "diagnostic privacy guard failed"
    );
    assert_eq!(
        errors.all.load(Ordering::SeqCst),
        1,
        "unexpected actual loop claim errors"
    );
    assert_eq!(
        errors.expected_context.load(Ordering::SeqCst),
        1,
        "real fourth CAS did not fail in the original mark-work-item-running context"
    );
    assert!(
        exact_outcomes.expect("domain readback failed"),
        "real exact recovery outcomes changed"
    );
    let failed = failed_snapshot.expect("post-drain external durable snapshot failed");
    assert!(
        failed
            .iter()
            .enumerate()
            .all(|(i, row)| row.id == fixture.ids[i]
                && row.status == WorkItemStatus::Pending
                && row.attempt == 0
                && row.payload == fixture.payloads[i]
                && row.last_error.is_none()),
        "advance_claim_prefix_fourth_cas_left_partial_durable_claims: {failed:?}"
    );
}
