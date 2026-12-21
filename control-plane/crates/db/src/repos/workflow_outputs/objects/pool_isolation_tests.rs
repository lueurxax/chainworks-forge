use super::*;
use crate::repos::workflow_outputs::{self, CommitOutputs};
use crate::review_storage as storage;
use crate::write_class::WriteLane;
use crate::writer::{
    begin_registered_immediate_transaction, class_a_operation, register_shared_writer, DbWriter,
};
use domain::ids::{IdeaId, RunId, StageExecutionId};
use sqlx::{PgPool};
use std::{sync::Arc, time::Duration};

struct Fixture {
    _dir: tempfile::TempDir,
    original: PgPool,
    cold: PgPool,
    cleanup: crate::pg_fixture::Cleanup,
    writers: Vec<Arc<DbWriter>>,
    pg: PgPool,
    run: RunId,
    idea: String,
    values: BTreeMap<String, String>,
    application: String,
}
impl Fixture {
    async fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let original_path = dir.path().join("original.sqlite");
        let cold_path = dir.path().join("cold.sqlite");
        let original =
            crate::pg_fixture::open(&format!("{}", original_path.display())).await?;
        let writer = Arc::new(DbWriter::new(original.clone()));
        register_shared_writer(&original, writer.clone()).await?;
        let application = format!("arch004-{}", uuid::Uuid::new_v4());
        let connection_application = application.clone();
        let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new()
            .max_connections(16)
            .after_connect(move |conn, _| {
                let application = connection_application.clone();
                Box::pin(async move {
                    sqlx::query("SELECT set_config('application_name',$1,false)")
                        .bind(application)
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            }))
            .await?;
        storage::verify_backend(&pg).await?;
        storage::install_backend(&original, pg.clone()).await?;
        let run = RunId::new();
        let idea = IdeaId::new().to_string();
        let stage = StageExecutionId::new().to_string();
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'fixture','fixture','now')",
        )
        .bind(&idea)
        .execute(&original)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','fixture','fixture','unused','unused','now')")
            .bind(run.to_string()).bind(&idea).execute(&original).await?;
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')")
            .bind(&stage).bind(run.to_string()).execute(&original).await?;
        crate::pg_fixture::require_route(&original, run, 1, storage::POSTGRES_BACKEND).await?;
        let mut values = BTreeMap::new();
        for i in 0..5 {
            values.insert(
                format!("proposal_review_pool_{i}"),
                format!("PG owned source {run} {i}: {}", "данные".repeat(1024)),
            );
        }
        for i in 0..2 {
            values.insert(
                format!("zz_local_pool_{i}"),
                format!("Local owned source {run} {i}: {}", "evidence".repeat(1024)),
            );
        }
        workflow_outputs::commit(
            &original,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: "arch004-seed",
                inputs: &[],
                outputs: &values,
            },
        )
        .await?;
        let (cold, cleanup) = crate::pg_fixture::cold_unprimed(&original, cold_path).await?;
        pg.close().await;
        let pg = cold.options().clone().max_connections(16)
            .connect_with((*cold.connect_options()).clone().application_name(&application)).await?;
        storage::backend::install_unprimed(&cold, pg.clone()).await?;
        let cold_writer = crate::writer::shared_writer_for(&cold).await.unwrap();
        let cold_root = object_root(&mut *cold.acquire().await?).await?.unwrap();
        anyhow::ensure!(cold.options().get_max_connections() == 5);
        let mut conn = cold.acquire().await?;
        for (name, body) in &values {
            let (root, reference) = if name.starts_with("proposal_review_") {
                let reference = storage::candidates::location_tx(&mut conn, run, name, 1)
                    .await?
                    .unwrap()
                    .reference;
                (storage::bodies::root_for_conn(&mut conn).await?, reference)
            } else {
                (
                    cold_root.clone(),
                    body_cache::local_reference(&sha256_hex(body.as_bytes()), body.len() as i64),
                )
            };
            anyhow::ensure!(
                !body_cache::contains(&root, &reference),
                "fixture source must really be cold: {name}"
            );
        }
        drop(conn);
        Ok(Self {
            _dir: dir,
            original,
            cold,
            cleanup,
            writers: vec![writer, cold_writer],
            pg,
            run,
            idea,
            values,
            application,
        })
    }
    async fn cleanup(self) -> Result<()> {
        for writer in &self.writers {
            writer.shutdown().await;
        }
        storage::validation_prefetch::shutdown(&self.original).await?;
        self.original.close().await;
        self.pg.close().await;
        self.cold.close().await;
        self.cleanup.await??;
        Ok(())
    }
}

async fn read_borrowed(pool: PgPool, run: RunId, name: String, hash: String) -> Result<String> {
    let mut conn = pool.acquire().await?;
    body_cache::preflight(content_for_output(&mut conn, run, &name, 1, &hash))
        .await
        .map(|(body, _)| body)
}
async fn case(fixture: &Fixture, mixed: bool) -> Result<()> {
    let mut lock = fixture.pg.begin().await?;
    sqlx::query("LOCK TABLE public.review_storage_outputs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await?;
    let mut borrowers = tokio::task::JoinSet::new();
    let mut aborts = Vec::new();
    let mut pauses = Vec::new();
    let names: Vec<_> = if mixed {
        vec![
            "proposal_review_pool_0",
            "proposal_review_pool_1",
            "zz_local_pool_0",
            "zz_local_pool_1",
        ]
    } else {
        vec![
            "proposal_review_pool_0",
            "proposal_review_pool_1",
            "proposal_review_pool_2",
            "proposal_review_pool_3",
        ]
    };
    for name in names {
        let pool = fixture.cold.clone();
        let run = fixture.run;
        let name = name.to_owned();
        let body = fixture.values[&name].clone();
        let hash = sha256_hex(body.as_bytes());
        let task = async move {
            let value = read_borrowed(pool, run, name, hash).await?;
            anyhow::ensure!(value == body, "source bytes changed");
            Ok::<_, anyhow::Error>(())
        };
        aborts.push(if mixed && pauses.len() < 2 && aborts.len() >= 2 {
            let pause = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
            pauses.push(pause.clone());
            borrowers.spawn(PAUSE_EXTERNAL_READ.scope(pause, task))
        } else {
            borrowers.spawn(task)
        });
    }
    for pause in &pauses {
        tokio::time::timeout(Duration::from_secs(1), pause.0.notified()).await?;
    }
    let remote = if mixed { 2_i64 } else { 4_i64 };
    tokio::time::timeout(Duration::from_secs(1),async {loop {
        let waiting:i64=sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE application_name=$1 AND wait_event_type='Lock' AND query LIKE '%review_storage_outputs%'")
            .bind(&fixture.application).fetch_one(&fixture.pg).await?;
        if waiting>=remote {return Ok::<_,anyhow::Error>(());}
        tokio::time::sleep(Duration::from_millis(5)).await;
    }}).await??;
    let (acquired, acquired_rx) = tokio::sync::oneshot::channel();
    let (reply, mut reply_rx) = tokio::sync::oneshot::channel();
    let (pool, run) = (fixture.cold.clone(), fixture.run);
    let name = "proposal_review_pool_4".to_owned();
    let hash = sha256_hex(fixture.values[&name].as_bytes());
    borrowers.spawn(async move {
        let mut conn = pool.acquire().await?;
        let _ = acquired.send(());
        let result = body_cache::preflight(content_for_output(&mut conn, run, &name, 1, &hash))
            .await
            .map(|(body, _)| body);
        let _ = reply.send(result);
        Ok(())
    });
    acquired_rx.await?;
    let fast = tokio::time::timeout(Duration::from_millis(250), &mut reply_rx).await;
    let fifth_unavailable = matches!(&fast,Ok(Ok(Err(error))) if matches!(error.downcast_ref::<StorageError>(),Some(StorageError::Unavailable)));
    let independent = tokio::time::timeout(Duration::from_millis(500), async {
        let mut tx = begin_registered_immediate_transaction(
            &fixture.cold,
            class_a_operation(
                "workflow_outputs.commit",
                WriteLane::OperatorCommand,
                "arch004-independent",
            ),
            "arch004-independent",
        )
        .await?;
        sqlx::query("UPDATE ideas SET title='responsive while dependency stalled' WHERE id=$1")
            .bind(&fixture.idea)
            .execute(&mut **tx)
            .await?;
        tx.commit().await?;
        Ok::<_, anyhow::Error>(())
    })
    .await;
    let stalled = aborts.iter().all(|task| !task.is_finished());
    let public_fresh = if mixed && fifth_unavailable {
        let record = workflow_outputs::read_at(&fixture.cold, run, "zz_local_pool_0", 1)
            .await?
            .unwrap();
        record.content == fixture.values["zz_local_pool_0"]
    } else {
        true
    };
    lock.rollback().await?;
    for pause in &pauses {
        pause.1.notify_waiters();
    }
    while let Some(done) = borrowers.join_next().await {
        done??;
    }
    // The failed baseline's fifth read was waiting on PG; collect it only after
    // releasing the real dependency lock, never to measure a fake fast result.
    if fast.is_err() {
        let _ = reply_rx.await?;
    }
    println!("ARCH004 mixed={mixed} physical_pg_waiters={remote} fourth_readers_stalled={stalled} fifth_retryable_fast={fifth_unavailable} independent_write={}",matches!(&independent,Ok(Ok(()))));
    anyhow::ensure!(
        stalled,
        "dependency must remain blocked during the independent command"
    );
    anyhow::ensure!(
        fifth_unavailable,
        "fifth borrowed external preflight did not fail fast with retryable Unavailable"
    );
    anyhow::ensure!(
        matches!(&independent, Ok(Ok(()))),
        "independent SQLite operator waited for the external dependency: {independent:?}"
    );
    anyhow::ensure!(
        public_fresh,
        "owned public reads were incorrectly gated by borrowed preflights"
    );
    let title: String = sqlx::query_scalar("SELECT title FROM ideas WHERE id=$1")
        .bind(&fixture.idea)
        .fetch_one(&fixture.cold)
        .await?;
    anyhow::ensure!(
        title == "responsive while dependency stalled",
        "independent domain write did not commit"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture and short exclusive outputs-table lock"]
async fn review_storage_borrowed_preflight_pg_preserves_operator_pool_slot() -> Result<()> {
    let fixture = Fixture::new().await?;
    let result = case(&fixture, false).await;
    fixture.cleanup().await?;
    result
}
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture and short exclusive outputs-table lock"]
async fn review_storage_borrowed_preflight_mixed_preserves_operator_pool_slot() -> Result<()> {
    let fixture = Fixture::new().await?;
    let result = case(&fixture, true).await;
    fixture.cleanup().await?;
    result
}
