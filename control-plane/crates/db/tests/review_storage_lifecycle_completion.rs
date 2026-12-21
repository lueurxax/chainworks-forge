//! R2 lifecycle regressions exercise durable SQLite state and real body files.
use anyhow::Result;
use db::review_storage::{self as storage, bodies, candidates, cleanup, Manifest};
use domain::ids::{IdeaId, RunId};
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::fd::AsRawFd,
    os::unix::fs::OpenOptionsExt,
};

async fn setup() -> Result<(tempfile::TempDir, PgPool, RunId)> {
    let dir = tempfile::tempdir()?;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    let run = RunId::new();
    let idea = IdeaId::new();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'lifecycle','test','now')")
        .bind(idea.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'review_storage','review_storage','unused','unused','now')").bind(run.to_string()).bind(idea.to_string()).execute(&pool).await?;
    Ok((dir, pool, run))
}
async fn prepare(
    pool: &PgPool,
    run: RunId,
    key: &str,
    bytes: &[u8],
) -> Result<storage::PreparedCandidate> {
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let body = bodies::BodyRef {
        access_scope_id: format!("run:{run}/review"),
        sha256: db::evidence_spool::sha256_hex(bytes),
        size_bytes: bytes.len() as i64,
        mime_type: "text/plain".into(),
    };
    let manifest = Manifest {
        schema_version: 1,
        run_id: run.to_string(),
        backend: storage::POSTGRES_BACKEND.into(),
        expected_generation: 0,
        inputs: vec![],
        absences: vec![],
        outputs: BTreeMap::from([("proposal_review_a".into(), body.clone())]),
        remote_outputs: BTreeSet::new(),
        sources: BTreeMap::new(),
        decisions: BTreeMap::new(),
    };
    let candidate = candidates::reserve(
        pool,
        &storage::route(pool, run).await?,
        manifest,
        key,
        &db::evidence_spool::sha256_hex(bytes),
    )
    .await?;
    bodies::put(&root, &body.access_scope_id, bytes, &body.mime_type).await?;
    candidates::mark_prepared(pool, &candidate).await?;
    Ok(candidate)
}
#[tokio::test]
async fn scheduler_and_idle_backup_read_committed_state_while_writer_is_busy() -> Result<()> {
    use db::repos::scheduler::{self, SchedulerServiceState};
    use std::time::Duration;

    let (_directory, pool, run) = setup().await?;
    let scope_id = run.to_string();
    let state = SchedulerServiceState {
        scope: "run".to_owned(),
        scope_id: scope_id.clone(),
        last_served_at: None,
        last_claimed_work_item_id: Some("committed".to_owned()),
        updated_at: chrono::Utc::now(),
    };
    scheduler::upsert_service_state(&pool, &state).await?;
    let mut held = db::writer::begin_repository_transaction(&pool, "scheduler.upsert_service_state").await?;
    sqlx::query("UPDATE scheduler_service_state SET last_claimed_work_item_id='in-flight' WHERE scope='run' AND scope_id=$1")
        .bind(&scope_id).execute(&mut **held).await?;
    let timeout = Duration::from_secs(2);
    let (observed, backup) = tokio::join!(
        tokio::time::timeout(timeout, scheduler::get_service_state(&pool, "run", &scope_id)),
        tokio::time::timeout(timeout, storage::recovery::pending_backup(&pool)),
    );
    held.rollback().await?;
    let scheduler_blocked = !matches!(&observed, Ok(Ok(_)));
    let backup_blocked = !matches!(&backup, Ok(Ok(_)));
    assert!(
        !scheduler_blocked && !backup_blocked,
        "readers queued behind the writer: scheduler={scheduler_blocked}, idle_backup={backup_blocked}"
    );
    assert_eq!(observed??.unwrap().last_claimed_work_item_id, state.last_claimed_work_item_id);
    assert!(backup??.is_none());
    Ok(())
}

async fn expire(pool: &PgPool, id: &str) -> Result<()> {
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=$1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}
#[tokio::test]
async fn original_key_rebuilds_after_cleanup_and_restart_but_conflicting_bytes_do_not() -> Result<()>
{
    let (dir, pool, run) = setup().await?;
    let first = prepare(&pool, run, "original", b"original bytes").await?;
    expire(&pool, &first.candidate_id).await?;
    assert!(cleanup::mark_candidate(&pool, &first.candidate_id).await?);
    assert!(
        prepare(&pool, run, "original", b"original bytes")
            .await
            .is_err(),
        "active deletion must fence rematerialization"
    );
    cleanup::finish_candidate(&pool, &first.candidate_id).await?;
    pool.close().await;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    assert!(
        prepare(&pool, run, "original", b"conflicting bytes")
            .await
            .is_err(),
        "cleanup cannot erase request commitment"
    );
    let rebuilt = prepare(&pool, run, "original", b"original bytes").await?;
    assert_eq!(
        rebuilt.candidate_id, first.candidate_id,
        "original operation identity survives GC"
    );
    let mut tx = db::writer::begin_repository_transaction(&pool, "review_storage.prepared").await?;
    candidates::verify_for_acceptance_tx(&mut tx, &rebuilt).await?;
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO workflow_output_generations(run_id,generation,stage_execution_id,base_generation,inputs_json,idempotency_key,request_hash,created_at) VALUES($1,1,$2,0,'[]','original',$3,'now')").bind(run.to_string()).bind(stage).bind(&rebuilt.request_hash).execute(&mut **tx).await?;
    candidates::accept_tx(&mut tx, &rebuilt, 1).await?;
    tx.commit().await?;
    cleanup::finish_candidate(&pool, &first.candidate_id).await?;
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    assert_eq!(
        tokio::fs::read(bodies::path(
            &root,
            &rebuilt.manifest.outputs["proposal_review_a"]
        )?)
        .await?,
        b"original bytes"
    );
    Ok(())
}
#[tokio::test]
async fn concurrent_cleanup_finisher_cannot_delete_while_another_owner_holds_lock() -> Result<()> {
    let (_dir, pool, run) = setup().await?;
    let first = prepare(&pool, run, "abandoned", b"same scoped bytes").await?;
    expire(&pool, &first.candidate_id).await?;
    assert!(cleanup::mark_candidate(&pool, &first.candidate_id).await?);
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let locks = root.join(".lifecycle-locks");
    std::fs::create_dir_all(&locks)?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open(locks.join(format!("cleanup-{}.lock", first.candidate_id)))?;
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert!(
        cleanup::finish_candidate(&pool, &first.candidate_id)
            .await
            .is_err(),
        "second finisher must not enter deletion after first owner has read the tombstone"
    );
    assert!(bodies::path(&root, &first.manifest.outputs["proposal_review_a"])?.exists());
    drop(lock);
    cleanup::finish_candidate(&pool, &first.candidate_id).await?;
    Ok(())
}

#[tokio::test]
async fn expired_backup_window_is_reconciled_without_operator_retry_after_restart() -> Result<()> {
    let (dir, pool, _run) = setup().await?;
    let first = storage::recovery::begin_backup(&pool, &dir.path().join("good")).await?;
    let verified = storage::recovery::complete_backup(&pool, &first).await?;
    let interrupted =
        storage::recovery::begin_backup(&pool, &dir.path().join("interrupted")).await?;
    sqlx::query("UPDATE review_storage_backup_windows SET state='capturing',deadline_ms=0 WHERE backup_id=$1").bind(&interrupted.backup_id).execute(&pool).await?;
    pool.close().await;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    assert!(
        storage::recovery::pending_backup(&pool).await?.is_none(),
        "expired durable capture must release its barrier under the original deadline"
    );
    let last: String = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        last, verified.backup_id,
        "failed restart reconciliation preserves last-good"
    );
    Ok(())
}

#[tokio::test]
async fn process_death_releases_cleanup_ownership_and_restart_finishes_original_operation(
) -> Result<()> {
    use std::{
        io::BufRead,
        process::{Command, Stdio},
    };
    struct Owner(std::process::Child);
    impl Drop for Owner {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let (dir, pool, run) = setup().await?;
    let first = prepare(&pool, run, "crash-owned", b"must survive stale finishers").await?;
    expire(&pool, &first.candidate_id).await?;
    assert!(cleanup::mark_candidate(&pool, &first.candidate_id).await?);
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let directory = root.join(".lifecycle-locks");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("cleanup-{}.lock", first.candidate_id));
    let mut child=Owner(Command::new("/usr/bin/python3").arg("-c").arg("import fcntl,sys,time; f=open(sys.argv[1],'a+'); fcntl.flock(f,fcntl.LOCK_EX); print('owned',flush=True); time.sleep(60)").arg(path).stdout(Stdio::piped()).spawn()?);
    let mut ready = String::new();
    std::io::BufReader::new(child.0.stdout.take().unwrap()).read_line(&mut ready)?;
    assert_eq!(ready.trim(), "owned");
    assert!(cleanup::finish_candidate(&pool, &first.candidate_id)
        .await
        .is_err());
    child.0.kill()?;
    child.0.wait()?;
    pool.close().await;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    cleanup::finish_candidate(&pool, &first.candidate_id).await?;
    let rebuilt = prepare(&pool, run, "crash-owned", b"must survive stale finishers").await?;
    assert_eq!(
        bodies::read(&root, &rebuilt.manifest.outputs["proposal_review_a"]).await?,
        b"must survive stale finishers"
    );
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
