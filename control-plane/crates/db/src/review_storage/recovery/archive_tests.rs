//! Run against a private REVIEW_STORAGE_TEST_DATABASE_URL. Each test owns a
//! fresh execution namespace and never deletes another namespace's rows.
use super::*;
use crate::{
    repos::workflow_outputs::{self as outputs, proofs, CommitOutputs},
    review_storage::{self as storage, lifecycle::archive_accepted_event},
    session_store, writer,
};
use domain::ids::{AgentExecutionId, IdeaId, StageExecutionId};
use futures_util::stream;

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/support/workflow_execution.rs"
));

const RAW: &[u8] = b"immutable post-backup proof";
struct Fixture {
    _root: tempfile::TempDir,
    file: String,
    pool: PgPool,
    pg: PgPool,
    event: i64,
    store: Arc<session_store::Store>,
}

async fn open(file: &str) -> Result<PgPool> {
    crate::pg_fixture::registered(file).await
}

impl Fixture {
    async fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let file = format!(
            "{}",
            root.path().join("archive").display()
        );
        let pool = open(&file).await?;
        let pg = crate::pg_fixture::server().await?;
        let e = Execution::proof_producer(&pool).await?;
        crate::pg_fixture::require_route(&pool, e.run, 1, storage::POSTGRES_BACKEND).await?;
        sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_outputs',json_build_array('a','proposal_review_binary')))::text WHERE id=$1")
            .bind(&e.agent).execute(&pool).await?;
        let backup = crate::pg_fixture::backup_destination(&pool).await?;
        let window = begin_backup(&pool, &backup).await?;
        complete_backup(&pool, &window).await?;
        let manifest: RecoveryManifest =
            serde_json::from_slice(&tokio::fs::read(backup.join("manifest.json")).await?)?;

        let upload = proofs::Upload {
            run_id: e.run,
            stage: &e.stage,
            execution: &e.agent,
            base: 0,
            name: "a",
            proof: proofs::Proof {
                sha256: sha256_hex(RAW),
                byte_length: RAW.len() as u64,
            },
        };
        let descriptor =
            proofs::upload(&pool, &upload, stream::iter([Ok::<_, ()>(RAW)]), || true).await?;
        crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
        let store = session_store::get(&pool).context("missing archive store")?;
        let values = BTreeMap::from([
            ("a".into(), descriptor),
            (
                "proposal_review_binary".into(),
                "exact body after A".repeat(32),
            ),
        ]);
        assert_eq!(
            outputs::commit(
                &pool,
                &CommitOutputs {
                    run_id: e.run,
                    stage_execution_id: &e.stage,
                    agent_execution_id: Some(&e.agent),
                    expected_generation: 0,
                    idempotency_key: "archive-after-A",
                    inputs: &[],
                    outputs: &values,
                }
            )
            .await?,
            1
        );
        session_store::flush_execution(&pool).await?;
        let event: i64 = sqlx::query_scalar(
            "SELECT event_id FROM public.publication_acceptances WHERE store_id=$1 AND run_id=$2 AND generation=1"
        ).bind(&store.id).bind(e.run.to_string()).fetch_one(&pg).await?;
        assert!(event > manifest.frontier);
        Ok(Self {
            _root: root,
            file,
            pool,
            pg,
            event,
            store,
        })
    }

    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.pool).await {
            writer.shutdown().await;
        }
        self.pool.close().await;
    }

    async fn finish(&self) -> Result<()> {
        self.stop().await;
        let mut tx = self.pg.begin().await?;
        for sql in [
            "DELETE FROM public.review_storage_decisions WHERE candidate_id IN
               (SELECT candidate_id FROM public.publication_acceptances WHERE store_id=$1)",
            "DELETE FROM public.review_storage_outputs WHERE candidate_id IN
               (SELECT candidate_id FROM public.publication_acceptances WHERE store_id=$1)",
            "DELETE FROM public.review_storage_candidates WHERE candidate_id IN
               (SELECT candidate_id FROM public.publication_acceptances WHERE store_id=$1)",
            "DELETE FROM public.run_progress WHERE store_id=$1",
            "DELETE FROM public.session_stores WHERE store_id=$1",
        ] {
            sqlx::query(sql)
                .bind(&self.store.id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.pg.close().await;
        Ok(())
    }

    async fn receipt(&self) -> Result<(String, String, i64)> {
        Ok(sqlx::query_as(
            "SELECT archive_path,manifest_hash,verified_at_ms FROM public.review_storage_event_archives
             WHERE store_id=$1 AND event_id=$2"
        ).bind(&self.store.id).bind(self.event).fetch_one(&self.pg).await?)
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn archive_queue_uses_pg_with_all_local_connections_held_and_no_replay() -> Result<()> {
    let f = Fixture::new().await?;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        assert_eq!(archive::due(&f.store, 10, 1).await?, [f.event]);
        assert_eq!(archive::frontier(&f.store).await?, 0);
        archive::defer(&f.store, f.event, 20).await?;
        assert!(archive::due(&f.store, 19, 64).await?.is_empty());
        assert_eq!(archive::due(&f.store, 20, 64).await?, [f.event]);
        let tick = storage::lifecycle::step(&f.pool).await?;
        assert_eq!((tick.archives_attempted, tick.archives_completed), (1, 1));
        assert_eq!(tick.cleanup_attempted, 0);
        assert!(tick.backup_outcome.is_none());
        let hash = archive_accepted_event(&f.pool, f.event).await?;
        let original = f.receipt().await?;
        assert_eq!(original.1, hash);
        assert!(archive::due(&f.store, now(), 64).await?.is_empty());
        assert_eq!(archive::frontier(&f.store).await?, f.event);
        archive::defer(&f.store, f.event, 30).await?;
        assert_eq!(archive_accepted_event(&f.pool, f.event).await?, hash);
        assert_eq!(f.receipt().await?, original);
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    drop(held);
    let removed:bool=sqlx::query_scalar(
        "SELECT to_regclass('forge.review_storage_archives') IS NULL
            AND to_regclass('forge.review_storage_archive_queue') IS NULL")
        .fetch_one(&f.pool).await?;
    assert!(removed);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn archive_queue_pg_outage_restart_and_quarantine_do_not_fall_back() -> Result<()> {
    let mut f = Fixture::new().await?;
    let id = f.store.id.clone();
    archive::defer(&f.store, f.event, 753).await?;
    f.store.pg.close().await;
    assert!(archive::due(&f.store, now(), 64).await.is_err());
    assert!(archive::defer(&f.store, f.event, 1).await.is_err());
    assert!(archive_accepted_event(&f.pool, f.event).await.is_err());
    f.stop().await;
    f.pool = open(&f.file).await?;
    assert!(archive::owner(&f.pg).await.is_err(),"an observer cannot act for an execution owner");
    assert!(archive::owner(&f.pool).await.is_ok());
    crate::pg_fixture::require_owner(&f.pool, f.pg.clone()).await?;
    f.store = session_store::get(&f.pool).context("missing reopened store")?;
    assert_eq!(f.store.id, id);
    assert!(archive::due(&f.store, 752, 64).await?.is_empty());
    assert_eq!(archive::due(&f.store, 753, 64).await?, [f.event]);
    sqlx::query(
        "INSERT INTO public.publication_guards(store_id,relation,identity,facts)
        VALUES($1,'review_source_quarantine','held','{}'::JSONB)",
    )
    .bind(&id)
    .execute(&f.pg)
    .await?;
    assert!(archive_accepted_event(&f.pool, f.event).await.is_err());
    assert!(archive::pointers(&f.store).await?.is_empty());
    sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1 AND relation='review_source_quarantine'")
        .bind(&id).execute(&f.pg).await?;
    archive_accepted_event(&f.pool, f.event).await?;
    assert_eq!(archive::pointers(&f.store).await?.len(), 1);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn archive_queue_post_a_sidecar_recovery_rechecks_receipt_and_digest() -> Result<()> {
    let f = Fixture::new().await?;
    let acceptance = archive::event(&f.store, f.event).await?.acceptance;
    acceptance.manifest(&f.pool).await?;
    archive_accepted_event(&f.pool, f.event).await?;
    let (path, hash, _) = f.receipt().await?;
    sqlx::query(
        "UPDATE public.review_storage_event_archives SET request_hash=REPEAT('0',64)
        WHERE store_id=$1 AND event_id=$2",
    )
    .bind(&f.store.id)
    .bind(f.event)
    .execute(&f.pg)
    .await?;
    assert!(archive::restore_pointer(&f.pool, &acceptance)
        .await
        .is_err());
    assert_eq!(archive::frontier(&f.store).await?, 0);
    sqlx::query(
        "DELETE FROM public.review_storage_event_archives WHERE store_id=$1 AND event_id=$2",
    )
    .bind(&f.store.id)
    .bind(f.event)
    .execute(&f.pg)
    .await?;
    let raw = f
        .store
        .object_root
        .as_ref()
        .unwrap()
        .join("proofs")
        .join(sha256_hex(RAW));
    tokio::fs::remove_file(&raw).await?;
    let source = || acceptance.source(&f.pool);
    let restored = source().await?;
    assert_eq!(sha256_hex(&serde_json::to_vec(&restored)?), hash);
    assert_eq!(tokio::fs::read(&raw).await?, RAW);
    assert_eq!(
        archive::due(&f.store, now(), 64).await?,
        [f.event],
        "restore cannot acknowledge a live archive"
    );
    tokio::fs::remove_file(&raw).await?;
    let sidecar = PathBuf::from(format!("{path}.proofs")).join(sha256_hex(RAW));
    tokio::fs::write(&sidecar, vec![0; RAW.len()]).await?;
    assert!(source().await.is_err());
    assert!(!raw.exists());
    f.finish().await
}
