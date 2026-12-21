use super::*;
use anyhow::{ensure, Context};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
};
use tracing::{span, subscriber::Interest, Event, Metadata, Subscriber};

#[derive(Default)]
struct Work {
    recording: AtomicBool,
    queries: AtomicU64,
    scalar_inputs: AtomicU64,
    input_batches: AtomicU64,
    batch_rows: AtomicU64,
}

#[derive(Default)]
struct StatementShape {
    scalar_input: bool,
    input_batch: bool,
    rows: u64,
}

impl tracing::field::Visit for StatementShape {
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "db.statement" {
            let value = value.trim_start();
            self.scalar_input = value.starts_with("SELECT kind,source_generation,source_sha256,basis_json FROM workflow_output_input_provenance");
            self.input_batch = value.starts_with("SELECT name,kind,source_generation,source_sha256,basis_json");
        }
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "rows_returned" {
            self.rows = value;
        }
    }
}

struct QueryCounter(Arc<Work>);

impl Subscriber for QueryCounter {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target() == "sqlx::query"
    }
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if self.enabled(metadata) {
            Interest::always()
        } else {
            Interest::never()
        }
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        if event.metadata().target() == "sqlx::query" && self.0.recording.load(Ordering::SeqCst) {
            self.0.queries.fetch_add(1, Ordering::SeqCst);
            let mut shape = StatementShape::default();
            event.record(&mut shape);
            if shape.scalar_input {
                self.0.scalar_inputs.fetch_add(1, Ordering::SeqCst);
            }
            if shape.input_batch {
                self.0.input_batches.fetch_add(1, Ordering::SeqCst);
                self.0.batch_rows.fetch_add(shape.rows, Ordering::SeqCst);
            }
        }
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
    fn max_level_hint(&self) -> Option<tracing::metadata::LevelFilter> {
        Some(tracing::metadata::LevelFilter::TRACE)
    }
}

struct Fixture {
    cleanup: Option<crate::pg_fixture::Cleanup>,
    pool: PgPool,
    writer: Arc<crate::writer::DbWriter>,
    recipient: Recipient,
    sources: Vec<SourceProvenance>,
}

impl Fixture {
    async fn pinned() -> Result<Self> {
        let (pool,cleanup) = crate::pg_fixture::pinned().await?;
        // A process-wide SQL observer must count only this authorization.
        crate::review_storage::validation_prefetch::shutdown(&pool).await?;
        let writer=crate::writer::shared_writer_for(&pool).await.context("missing writer")?;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT run_id,sources_json FROM review_storage_accepted_items ORDER BY source_review_pass_id,review_pass_id,item_id,item_revision",
        ).fetch_all(&pool).await?;
        ensure!(rows.len() == 12, "pinned membership population changed");
        let run: RunId = rows[0].0.parse()?;
        let mut sources = Vec::new();
        for (row_run, json) in rows {
            ensure!(row_run == run.to_string(), "foreign pinned membership");
            for source in serde_json::from_str::<Vec<SourceReference>>(&json)? {
                let source = SourceProvenance::from(source);
                if !sources.contains(&source) {
                    sources.push(source);
                }
            }
        }
        ensure!(sources.len() == 15, "pinned root population changed");
        Ok(Self {
            cleanup:Some(cleanup),
            pool,
            writer,
            recipient: Recipient::Principal {
                run_id: run,
                principal_id: "reader".into(),
            },
            sources,
        })
    }

    async fn close(self) {
        self.writer.shutdown().await;
        self.pool.close().await;
        if let Some(cleanup)=self.cleanup { cleanup.await.unwrap().unwrap(); }
    }
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Direct,
    Queued,
    UnbatchedQueued,
}

fn init_observer() -> Result<Arc<Work>> {
    let work = Arc::new(Work::default());
    tracing::subscriber::set_global_default(QueryCounter(work.clone()))
        .map_err(|error| anyhow::anyhow!("isolated query observer unavailable: {error}"))?;
    Ok(work)
}

async fn authorize_in_mode(
    tx: &mut crate::writer::QueuedTransaction,
    f: &Fixture,
    mode: Mode,
) -> Result<AuthorizationReceipt> {
    match mode {
        Mode::Direct => authorize_sources_conn(tx, &f.recipient, &f.sources).await,
        Mode::Queued => authorize_sources_queued(tx, &f.recipient, &f.sources).await,
        Mode::UnbatchedQueued => {
            authorize_sources_read(
                &mut Reader::queued_without_input_batch(tx),
                &f.recipient,
                &f.sources,
            )
            .await
        }
    }
}

async fn measured(
    f: &Fixture,
    work: &Arc<Work>,
    mode: Mode,
) -> Result<(AuthorizationReceipt, u64, u64)> {
    let mut tx =
        crate::writer::begin_repository_transaction(&f.pool, "review_storage.search_snapshot")
            .await?;
    let before=crate::pg_fixture::transaction_reads(&mut tx).await?;
    work.queries.store(0, Ordering::SeqCst);
    work.scalar_inputs.store(0, Ordering::SeqCst);
    work.input_batches.store(0, Ordering::SeqCst);
    work.batch_rows.store(0, Ordering::SeqCst);
    work.recording.store(true, Ordering::SeqCst);
    let result = authorize_in_mode(&mut tx, f, mode).await;
    work.recording.store(false,Ordering::SeqCst);
    let queries=work.queries.load(Ordering::SeqCst);
    let reads=crate::pg_fixture::transaction_reads(&mut tx).await?-before;
    tx.commit().await?;
    let mut connection = f.pool.acquire().await?;
    sqlx::query("SELECT 1").execute(&mut *connection).await?;
    ensure!(
        work.queries.load(Ordering::SeqCst) == queries,
        "measurement handler/completion counter leaked past authorization"
    );
    drop(connection);
    eprintln!(
        "writer input statement shapes mode={mode:?}: scalar_inputs={} batches={} batch_rows={}",
        work.scalar_inputs.load(Ordering::SeqCst),
        work.input_batches.load(Ordering::SeqCst),
        work.batch_rows.load(Ordering::SeqCst)
    );
    Ok((result?, queries, reads))
}

#[tokio::test]
#[ignore = "requires hash-verified original run-13; run exact in isolated process"]
async fn queued_writer_reduces_actual_sql_work_on_pinned_graph() -> Result<()> {
    let work = init_observer()?;
    let mut measurements = Vec::new();
    for order in [[Mode::Direct, Mode::Queued], [Mode::Queued, Mode::Direct]] {
        let fixture = Fixture::pinned().await?;
        // Prove the observer receives actual SQLx events. Setup and
        // this sentinel population are excluded from authorization counters.
        let mut connection = fixture.pool.acquire().await?;
        work.queries.store(0, Ordering::SeqCst);
        work.recording.store(true, Ordering::SeqCst);
        for _ in 0..3 {
            sqlx::query("SELECT 1").execute(&mut *connection).await?;
        }
        work.recording.store(false, Ordering::SeqCst);
        ensure!(
            work.queries.load(Ordering::SeqCst) == 3,
            "SQLx completion counter is not live"
        );
        drop(connection);
        let first = measured(&fixture, &work, order[0])
            .await
            .context("first authorization")?;
        let second = measured(&fixture, &work, order[1])
            .await
            .context("second authorization")?;
        ensure!(
            first.0 == second.0,
            "direct and queued authorization receipts differ"
        );
        let (direct, queued) = if matches!(order[0], Mode::Direct) {
            (first, second)
        } else {
            (second, first)
        };
        ensure!(
            direct.1 > 0 && direct.2 > 0 && queued.1 > 0 && queued.2 > 0,
            "disabled work counter"
        );
        eprintln!("writer metadata order={order:?}: direct_queries={} direct_reads={} queued_queries={} queued_reads={} expanded_sources={}", direct.1, direct.2, queued.1, queued.2, direct.0.sources.len());
        measurements.push((direct.1, direct.2, queued.1, queued.2));
        fixture.close().await;
    }
    for (direct_queries, direct_reads, queued_queries, queued_reads) in measurements {
        ensure!(queued_queries < direct_queries && queued_reads < direct_reads,
            "fresh writer repeated metadata SQL: direct={direct_queries}/{direct_reads}, queued={queued_queries}/{queued_reads}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires hash-verified original run-13; run exact in isolated process"]
async fn queued_writer_batch_reduces_actual_sql_work_on_pinned_graph() -> Result<()> {
    let work = init_observer()?;
    let mut measurements = Vec::new();
    for order in [
        [Mode::UnbatchedQueued, Mode::Queued],
        [Mode::Queued, Mode::UnbatchedQueued],
    ] {
        let fixture = Fixture::pinned().await?;
        let original = measured(&fixture, &work, Mode::Direct).await?;
        let first = measured(&fixture, &work, order[0]).await?;
        let second = measured(&fixture, &work, order[1]).await?;
        ensure!(
            first.0 == second.0 && first.0 == original.0,
            "batch changed receipt or expanded source order"
        );
        let (control, candidate) = if matches!(order[0], Mode::UnbatchedQueued) {
            (first, second)
        } else {
            (second, first)
        };
        ensure!(
            control.1 > 0 && control.2 > 0 && candidate.1 > 0 && candidate.2 > 0,
            "disabled work counter"
        );
        eprintln!("writer input batch order={order:?}: direct_queries={} direct_reads={} control_queries={} control_reads={} batch_queries={} batch_reads={} signed_reads_delta_vs_control={} expanded_sources={}", original.1, original.2, control.1, control.2, candidate.1, candidate.2, candidate.2 as i64-control.2 as i64, control.0.sources.len());
        measurements.push((control.1, control.2, candidate.1, candidate.2, original.2));
        fixture.close().await;
    }
    for (control_queries, control_reads, candidate_queries, candidate_reads, original_reads) in measurements
    {
        ensure!(candidate_queries < control_queries && candidate_reads < original_reads,
            "declared-input work did not meet declared tradeoff: control={control_queries}/{control_reads}, batch={candidate_queries}/{candidate_reads}, original_reads={original_reads}");
    }
    Ok(())
}

#[path = "writer_metadata_guards.rs"]
mod guards;

#[path = "writer_input_batch_guards.rs"]
mod batch_guards;
