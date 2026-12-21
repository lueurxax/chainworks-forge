use super::*;
use crate::review_storage::{self as storage, bodies, candidates, Manifest};
use anyhow::Result;
use domain::ids::{IdeaId, RunId};
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
pub(super) async fn setup() -> Result<(tempfile::TempDir, PgPool, RunId)> {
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
async fn abandoned(pool: &PgPool, run: RunId, key: &str) -> Result<String> {
    let bytes = key.as_bytes();
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let body = bodies::put(&root, &format!("run:{run}/review"), bytes, "text/plain").await?;
    let manifest = Manifest {
        schema_version: 1,
        run_id: run.to_string(),
        backend: storage::POSTGRES_BACKEND.into(),
        expected_generation: 0,
        inputs: vec![],
        absences: vec![],
        outputs: BTreeMap::from([("proposal_review_a".into(), body)]),
        remote_outputs: BTreeSet::new(),
        sources: BTreeMap::new(),
        decisions: BTreeMap::new(),
    };
    let c = candidates::reserve(
        pool,
        &storage::route(pool, run).await?,
        manifest,
        key,
        &crate::evidence_spool::sha256_hex(bytes),
    )
    .await?;
    candidates::mark_prepared(pool, &c).await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=$1")
        .bind(&c.candidate_id)
        .execute(pool)
        .await?;
    Ok(c.candidate_id)
}
#[tokio::test]
async fn lifecycle_step_resumes_persisted_deletion_and_bounds_expired_selection() -> Result<()> {
    let (_dir, pool, run) = setup().await?;
    let marked = abandoned(&pool, run, "marked-before-crash").await?;
    assert!(storage::cleanup::mark_candidate(&pool, &marked).await?);
    for i in 0..12 {
        abandoned(&pool, run, &format!("expired-{i}")).await?;
    }
    let report = step(&pool).await?;
    assert!(report.cleanup_completed > 0);
    assert!(
        report.cleanup_attempted <= 8,
        "one tick must have a fixed external work bound"
    );
    let state: String =
        sqlx::query_scalar("SELECT state FROM review_storage_cleanup WHERE candidate_id=$1")
            .bind(marked)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        state, "deleted",
        "durable in-flight mark is resumed before new work"
    );
    let remaining:i64=sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_candidates c WHERE state<>'accepted' AND NOT EXISTS(SELECT 1 FROM review_storage_cleanup x WHERE x.candidate_id=c.candidate_id AND x.state='deleted')").fetch_one(&pool).await?;
    assert!(
        remaining > 0,
        "remaining work is left durably for the next tick"
    );
    while step(&pool).await?.cleanup_completed > 0 {}
    Ok(())
}
#[tokio::test]
async fn lifecycle_worker_resumes_backup_after_reopen_and_allows_operator_cancellation(
) -> Result<()> {
    let (dir, pool, _run) = setup().await?;
    let root = owned_root(&pool, "backups").await?;
    let window =
        storage::recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string()))
            .await?;
    let deadline = window.deadline_ms;
    sqlx::query("UPDATE review_storage_backup_windows SET state='capturing' WHERE backup_id=$1")
        .bind(&window.backup_id)
        .execute(&pool)
        .await?;
    pool.close().await;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    let (stop, rx) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(run_worker(pool.clone(), rx));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let state: String = sqlx::query_scalar(
                "SELECT state FROM review_storage_backup_windows WHERE backup_id=$1",
            )
            .bind(&window.backup_id)
            .fetch_one(&pool)
            .await?;
            if state == "verified" {
                break Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await??;
    stop.send(true)?;
    worker.await?;
    let actual: i64 = sqlx::query_scalar(
        "SELECT deadline_ms FROM review_storage_backup_windows WHERE backup_id=$1",
    )
    .bind(&window.backup_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        actual, deadline,
        "restart cannot extend the approved freeze"
    );
    let second =
        storage::recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string()))
            .await?;
    cancel_pending_backup(&pool, &second.backup_id).await?;
    assert!(storage::recovery::pending_backup(&pool).await?.is_none());
    let last: String = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(last, window.backup_id);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn operator_archive_and_physical_loss_restore_use_owned_paths_and_current_policy(
) -> Result<()> {
    use crate::repos::{
        review_source_access::{self as access, PolicyRule, Recipient},
        workflow_outputs::{self as outputs, CommitOutputs},
    };
    let (_dir, pool, run) = setup().await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(4)).await?;
    storage::verify_backend(&pg).await?;
    storage::install_backend(&pool, pg.clone()).await?;
    let backup_pg = pg.clone();
    storage::backend::register_native_backup_loader(
        &pool,
        Arc::new(move || {
            let pg = backup_pg.clone();
            Box::pin(async move {
                Ok(storage::backend::BackupSession {
                    pool: pg,
                    native: true,
                })
            })
        }),
    )
    .await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    let a = BTreeMap::from([("proposal_review_a".into(), "backup A".into())]);
    outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "a",
            inputs: &[],
            outputs: &a,
        },
    )
    .await?;
    let root = owned_root(&pool, "backups").await?;
    let window =
        storage::recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string()))
            .await?;
    storage::recovery::complete_backup(&pool, &window).await?;
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: "revoked-after-backup".into(),
    };
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: recipient.clone(),
            source_name: "proposal_review_a".into(),
            allowed: false,
        }],
    )
    .await?;
    let b = BTreeMap::from([("proposal_review_b".into(), "archived B".into())]);
    outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "b",
            inputs: &[],
            outputs: &b,
        },
    )
    .await?;
    let event: i64 = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=2",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    archive_accepted_event(&pool, event).await?;
    for query in ["DELETE FROM review_storage_decisions WHERE candidate_id IN (SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1)","DELETE FROM review_storage_outputs WHERE candidate_id IN (SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1)","DELETE FROM review_storage_candidates WHERE run_id=$1"]{
        sqlx::query(query).bind(run.to_string()).execute(&pg).await?;
    }
    assert!(restore_last_verified(&pool).await?.is_empty());
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_b", 2)
            .await?
            .unwrap()
            .content,
        "archived B"
    );
    let reference = access::workflow_reference_at(&pool, run, "proposal_review_a", 2).await?;
    assert!(
        access::authorize(&pool, &recipient, &[reference])
            .await
            .is_err(),
        "restore must preserve post-backup revocation"
    );
    // Persisted caller-controlled archive path must never become a daemon read.
    sqlx::query(
        "UPDATE public.review_storage_event_archives SET archive_path='/private/tmp/not-owned' WHERE store_id=current_setting('chainworks.store_id') AND verified_at_ms IS NOT NULL AND event_id=$1",
    )
    .bind(event)
    .execute(&pool)
    .await?;
    assert!(restore_last_verified(&pool).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn lifecycle_archive_batch_makes_progress_on_a_publication_burst() -> Result<()> {
    use crate::repos::workflow_outputs::{self as outputs, CommitOutputs};
    let (_dir, pool, run) = setup().await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(4)).await?;
    storage::verify_backend(&pg).await?;
    storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    for i in 0..12 {
        let values = BTreeMap::from([(
            format!("proposal_review_{i}"),
            format!("original archived body {i}"),
        )]);
        outputs::commit(
            &pool,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: i,
                idempotency_key: &format!("burst-{i}"),
                inputs: &[],
                outputs: &values,
            },
        )
        .await?;
    }
    let started = std::time::Instant::now();
    step(&pool).await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.review_storage_event_archives WHERE store_id=current_setting('chainworks.store_id') AND verified_at_ms IS NOT NULL")
        .fetch_one(&pool)
        .await?;
    assert!(
        count >= 8,
        "one tick must drain a native publication burst, got {count}"
    );
    assert!(count <= 64, "one tick has a fixed archive work bound");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "batch must not monopolize the lifecycle worker"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn archive_receipt_requires_the_original_sqlite_acceptance_commitment() -> Result<()> {
    use crate::repos::workflow_outputs::{self as outputs, CommitOutputs};
    let (_dir, pool, run) = setup().await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(4)).await?;
    storage::verify_backend(&pg).await?;
    storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    let values = BTreeMap::from([("proposal_review_a".into(), "unaltered body".into())]);
    outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "a",
            inputs: &[],
            outputs: &values,
        },
    )
    .await?;
    let (event, id): (i64, String) = sqlx::query_as(
        "SELECT event_id,candidate_id FROM review_storage_acceptances WHERE run_id=$1",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    sqlx::query("UPDATE review_storage_candidates SET request_hash=$1 WHERE candidate_id=$2")
        .bind("b".repeat(64))
        .bind(id)
        .execute(&pg)
        .await?;
    assert!(
        archive_accepted_event(&pool, event).await.is_err(),
        "a self-consistent PG envelope cannot replace the accepted request commitment"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM public.review_storage_event_archives WHERE store_id=current_setting('chainworks.store_id') AND verified_at_ms IS NOT NULL AND event_id=$1")
            .bind(event)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        count, 0,
        "unverified metadata must not advance the archive frontier"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_original_cleanup_replay_survives_stale_finisher_and_verified_backup() -> Result<()>
{
    use crate::repos::workflow_outputs::{self as outputs, CommitOutputs};
    use std::{os::fd::AsRawFd, os::unix::fs::OpenOptionsExt};
    let (_dir, pool, run) = setup().await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(4)).await?;
    storage::verify_backend(&pg).await?;
    storage::install_backend(&pool, pg.clone()).await?;
    let backup_pg = pg.clone();
    storage::backend::register_native_backup_loader(
        &pool,
        Arc::new(move || {
            let pool = backup_pg.clone();
            Box::pin(async move { Ok(storage::backend::BackupSession { pool, native: true }) })
        }),
    )
    .await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    let values = BTreeMap::from([(
        "proposal_review_a".into(),
        "same scoped bytes after collection".into(),
    )]);
    let req = CommitOutputs {
        run_id: run,
        stage_execution_id: &stage,
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "original",
        inputs: &[],
        outputs: &values,
    };
    outputs::prepare(&pool, &req).await?;
    let id: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=$1")
        .bind(&id)
        .execute(&pool)
        .await?;
    assert!(cleanup::mark_candidate(&pool, &id).await?);
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    std::fs::create_dir_all(root.join(".lifecycle-locks"))?;
    let owner = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open(
            root.join(".lifecycle-locks")
                .join(format!("cleanup-{id}.lock")),
        )?;
    assert_eq!(
        unsafe { libc::flock(owner.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert!(
        cleanup::finish_candidate(&pool, &id).await.is_err(),
        "B cannot read a stale mark while A owns deletion"
    );
    assert!(
        outputs::prepare(&pool, &req).await.is_err(),
        "pathname reuse is fenced through A's completion"
    );
    drop(owner);
    cleanup::finish_candidate(&pool, &id).await?;
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    assert_eq!(
        outputs::commit(&pool, &req).await?,
        1,
        "original-key acceptance is idempotent"
    );
    cleanup::finish_candidate(&pool, &id).await?;
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_a", 1)
            .await?
            .unwrap()
            .content,
        "same scoped bytes after collection"
    );
    let backups = owned_root(&pool, "backups").await?;
    let window =
        recovery::begin_backup(&pool, &backups.join(uuid::Uuid::new_v4().to_string())).await?;
    recovery::complete_backup(&pool, &window).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn live_capture_does_not_reserve_an_expiry_write_before_its_deadline() -> Result<()> {
    let (_dir, pool, run) = setup().await?;
    let pg = crate::pg_fixture::server().await?;
    storage::verify_backend(&pg).await?;
    storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    crate::pg_fixture::require_owner(&pool,pg.clone()).await?;
    let root = owned_root(&pool, "backups").await?;
    let window = recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string())).await?;
    let holder = cleanup::lifecycle_lock(&pool, &format!("backup-{}",window.backup_id)).await?;
    let mut connections = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        connections.push(pool.acquire().await?);
    }
    let report = tokio::time::timeout(std::time::Duration::from_secs(2),step(&pool)).await??;
    assert!(report.backup_outcome.is_none());
    drop(connections);
    let same = recovery::pending_backup(&pool).await?.unwrap();
    assert_eq!(same.backup_id,window.backup_id);
    assert_eq!(same.deadline_ms,window.deadline_ms);
    recovery::cancel_backup(&pool,&window.backup_id).await?;
    assert!(recovery::pending_backup(&pool).await?.is_none());
    drop(holder);
    crate::writer::shared_writer_for(&pool).await.unwrap().shutdown().await;
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn backup_final_manifest_io_respects_original_deadline_and_preserves_last_good() -> Result<()>
{
    use std::{ffi::CString, io::Write, os::unix::ffi::OsStrExt};
    let (_dir, pool, _run) = setup().await?;
    let root = owned_root(&pool, "backups").await?;
    let good = recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string())).await?;
    recovery::complete_backup(&pool, &good).await?;
    let mut stalled =
        recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string())).await?;
    let budget = Duration::from_secs(5);
    let budget_started = std::time::Instant::now();
    let original_deadline = budget_started + budget;
    stalled.deadline_ms = now() + budget.as_millis() as i64;
    sqlx::query("UPDATE review_storage_backup_windows SET deadline_ms=$1 WHERE backup_id=$2")
        .bind(stalled.deadline_ms)
        .bind(&stalled.backup_id)
        .execute(&pool)
        .await?;
    let fifo = stalled.destination.join("manifest.json");
    let path = CString::new(fifo.as_os_str().as_bytes())?;
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    // Connect as soon as the real reader opens the FIFO, then leave that read
    // blocked beyond the original deadline. The unit budget allows setup I/O;
    // it does not change the service's operating budget or restart its timer.
    let unblock = std::thread::spawn(move || -> std::io::Result<Option<std::time::Instant>> {
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
        let release_at = original_deadline + Duration::from_millis(500);
        let connect_deadline = release_at + Duration::from_secs(2);
        while std::time::Instant::now() < connect_deadline {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
            {
                Ok(mut file) => {
                    if !file.metadata()?.file_type().is_fifo() {
                        return Err(std::io::Error::other("fixture FIFO was replaced"));
                    }
                    let connected_at = std::time::Instant::now();
                    std::thread::sleep(release_at.saturating_duration_since(connected_at));
                    file.write_all(b"blocked filesystem read")?;
                    return Ok(Some(connected_at));
                }
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => return Err(error),
            }
        }
        // A failed fixture must also release a filesystem task queued after the
        // timeout. This endpoint wakes an in-flight FIFO open/read; unlinking
        // prevents a later path open from waiting forever without a writer.
        let rescue = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)?;
        std::fs::remove_file(&fifo)?;
        drop(rescue);
        Ok(None)
    });
    // Spend part of the window before completing it. A fresh timer started by
    // complete_backup (or by the final read) must not extend this deadline.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let result = recovery::complete_backup(&pool, &stalled).await;
    let elapsed = budget_started.elapsed();
    // Always release and join owned filesystem work before any assertion can
    // unwind the fixture's directory and Tokio runtime.
    let reader_connected = tokio::task::spawn_blocking(move || unblock.join().unwrap()).await??;
    eprintln!(
        "final-manifest result={result:?} original-window elapsed={elapsed:?} reader-connected-after={:?}",
        reader_connected.map(|at| at.duration_since(budget_started))
    );
    assert_eq!(result.unwrap_err().to_string(), "operating_budget_exceeded");
    assert!(
        reader_connected.is_some_and(|at| at < original_deadline),
        "fixture did not reach the final manifest read before the original deadline"
    );
    assert!(
        elapsed >= budget - Duration::from_millis(100)
            && elapsed < budget + Duration::from_millis(250),
        "final manifest filesystem I/O outlived the original deadline: {elapsed:?}"
    );
    let persisted_deadline: i64 = sqlx::query_scalar(
        "SELECT deadline_ms FROM review_storage_backup_windows WHERE backup_id=$1",
    )
    .bind(&stalled.backup_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(persisted_deadline, stalled.deadline_ms);
    let state: String =
        sqlx::query_scalar("SELECT state FROM review_storage_backup_windows WHERE backup_id=$1")
            .bind(&stalled.backup_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        state, "failed",
        "deadline expiry must release the durable barrier without another worker tick"
    );
    let last: String = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(last, good.backup_id);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn cleanup_tick_bounds_cumulative_remote_wait_and_keeps_sqlite_writer_available() -> Result<()>
{
    use crate::repos::workflow_outputs::{self as outputs, CommitOutputs};
    let (_dir, pool, run) = setup().await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(8)).await?;
    storage::verify_backend(&pg).await?;
    storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    for i in 0..3 {
        let values = BTreeMap::from([(
            format!("proposal_review_{i}"),
            format!("abandoned original body {i}"),
        )]);
        outputs::prepare(
            &pool,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: &format!("abandoned-{i}"),
                inputs: &[],
                outputs: &values,
            },
        )
        .await?;
    }
    let mut blocked = pg.begin().await?;
    sqlx::query("SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1 FOR UPDATE")
        .bind(run.to_string())
        .fetch_all(&mut *blocked)
        .await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE run_id=$1")
        .bind(run.to_string())
        .execute(&pool)
        .await?;
    let started = std::time::Instant::now();
    let worker_pool = pool.clone();
    let tick = tokio::spawn(async move { step(&worker_pool).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let writer_started = std::time::Instant::now();
    let mut independent =
        begin_repository_transaction(&pool, "review_storage.lifecycle_retry").await?;
    sqlx::query("UPDATE ideas SET body='independent write during remote cleanup' WHERE id=(SELECT idea_id FROM runs WHERE id=$1)").bind(run.to_string()).execute(&mut **independent).await?;
    independent.commit().await?;
    assert!(
        writer_started.elapsed() < Duration::from_millis(500),
        "GC must not hold DbWriter across PostgreSQL waits"
    );
    tick.await??;
    let elapsed = started.elapsed();
    blocked.rollback().await?;
    assert!(
        elapsed < Duration::from_secs(3),
        "one tick accumulated multiple remote deadlines: {elapsed:?}"
    );
    // The failed/deferred mark remains recoverable once the real dependency lock
    // is released; a later tick finishes all work without restart.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    step(&pool).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_cleanup WHERE state='deleted'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 3);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn restore_fences_publication_before_first_manifest_read() -> Result<()> {
    use crate::repos::workflow_outputs::{self as outputs, CommitOutputs};
    use std::{
        ffi::CString,
        io::Write,
        os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    };
    let (_dir, pool, run) = setup().await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(8)).await?;
    storage::verify_backend(&pg).await?;
    storage::install_backend(&pool, pg.clone()).await?;
    let backup_pg = pg.clone();
    storage::backend::register_native_backup_loader(
        &pool,
        Arc::new(move || {
            let pool = backup_pg.clone();
            Box::pin(async move { Ok(storage::backend::BackupSession { pool, native: true }) })
        }),
    )
    .await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    let values = BTreeMap::from([("proposal_review_a".into(), "healthy accepted A".into())]);
    outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "a",
            inputs: &[],
            outputs: &values,
        },
    )
    .await?;
    let root = owned_root(&pool, "backups").await?;
    let good = recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string())).await?;
    recovery::complete_backup(&pool, &good).await?;
    let path = good.destination.join("manifest.json");
    let bytes = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    let cpath = CString::new(path.as_os_str().as_bytes())?;
    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
    let (reader_started, reader) = tokio::sync::oneshot::channel();
    let (release, hold) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        let mut file = loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(file) => break file,
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => return Err(error),
            }
        };
        let _ = reader_started.send(());
        let _ = hold.recv_timeout(Duration::from_secs(10));
        file.write_all(&bytes)?;
        drop(file);
        std::fs::remove_file(&path)?;
        std::fs::write(path, bytes)
    });
    let candidate: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    let pin = cleanup::pin_reader(&pool, &candidate).await?;
    let restore_pool = pool.clone();
    let restore = tokio::spawn(async move { restore_last_verified(&restore_pool).await });
    let mut reader = reader;
    let entered_early = tokio::time::timeout(Duration::from_millis(100), &mut reader)
        .await
        .is_ok();
    cleanup::release_reader(&pool, &pin).await?;
    if !entered_early {
        tokio::time::timeout(Duration::from_secs(5), reader).await??;
    }
    let late_pin = cleanup::pin_reader(&pool, &candidate).await;
    let placement = additional_run(&pool).await;
    let transfer=sqlx::query("UPDATE review_storage_routes SET epoch=epoch+1 WHERE run_id=$1")
        .bind(run.to_string()).execute(&pool).await;
    let b = BTreeMap::from([(
        "proposal_review_b".into(),
        "must not publish during restore".into(),
    )]);
    let publication = outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "b",
            inputs: &[],
            outputs: &b,
        },
    )
    .await;
    release.send(())?;
    tokio::task::spawn_blocking(move || writer.join().unwrap()).await??;
    let restored = restore.await?;
    assert!(
        publication.is_err(),
        "restore must own the global PG fence before reading any backup body"
    );
    assert!(
        placement.is_err(),
        "empty-run PG placement must share the restore fence"
    );
    assert!(transfer.is_err(), "route edits must share the restore fence");
    assert!(
        !entered_early,
        "restore opened the manifest while a reader was active"
    );
    assert!(late_pin.is_err(), "a reader entered during live restore");
    assert!(restored?.is_empty());
    let after = cleanup::pin_reader(&pool, &candidate).await?;
    cleanup::release_reader(&pool, &after).await?;
    Ok(())
}

async fn additional_run(pool: &PgPool) -> Result<RunId> {
    let mut tx=pool.begin().await?;
    let run = RunId::new();
    let idea = IdeaId::new();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'lifecycle','test','now')")
        .bind(idea.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'review_storage','review_storage','unused','unused','now')").bind(run.to_string()).bind(idea.to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(run)
}
#[tokio::test]
async fn active_backup_fences_all_postgres_route_changes(
) -> Result<()> {
    let (_dir, pool, run) = setup().await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let pg_epoch = storage::route(&pool, run).await?.epoch;
    let empty = additional_run(&pool).await?;
    let independent = additional_run(&pool).await?;
    let root = owned_root(&pool, "backups").await?;
    let window =
        recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string())).await?;
    let placement=additional_run(&pool).await;
    let freeze=crate::pg_fixture::race_epoch(&pool,run,pg_epoch,"active","freezing").await;
    for run in [empty,independent] {
        assert!(crate::pg_fixture::race_epoch(&pool,run,1,"active","freezing").await.is_err());
        crate::pg_fixture::require_route(&pool,run,1,storage::POSTGRES_BACKEND).await?;
    }
    recovery::cancel_backup(&pool, &window.backup_id).await?;
    assert!(
        placement.is_err(),
        "PG placement must be fenced by the global lifecycle window"
    );
    assert!(
        freeze.is_err(),
        "PG route freeze must not race a lifecycle snapshot"
    );
    Ok(())
}

#[tokio::test]
async fn restore_expected_point_and_orphan_restart_reconciliation_are_fail_closed() -> Result<()> {
    let (dir, pool, run) = setup().await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let root = owned_root(&pool, "backups").await?;
    let good = recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string())).await?;
    recovery::complete_backup(&pool, &good).await?;
    assert!(
        restore_last_verified_expected(&pool, &uuid::Uuid::new_v4().to_string())
            .await
            .is_err()
    );
    assert_eq!(
        storage::route(&pool, run).await?.state,
        "active",
        "bad expected ID cannot hold healthy history"
    );
    let fence = restore::begin_restore(&pool, &good.backup_id, now() + 120_000).await?;
    assert_eq!(storage::route(&pool, run).await?.state, "held");
    pool.close().await;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    step(&pool).await?;
    let (state, reason): (String, String) = sqlx::query_as(
        "SELECT state,error_code FROM review_storage_backup_windows WHERE backup_id=$1",
    )
    .bind(&fence.restore_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        (state.as_str(), reason.as_str()),
        ("failed", "restore_interrupted")
    );
    assert_eq!(
        storage::route(&pool, run).await?.state,
        "held",
        "orphan restore cannot publish an unverified route"
    );
    assert!(recovery::pending_backup(&pool).await?.is_none());
    let last: String = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(last, good.backup_id);
    Ok(())
}

#[tokio::test]
async fn restore_final_cas_rechecks_policy_and_original_deadline() -> Result<()> {
    use crate::repos::review_source_access::{self as access, PolicyRule, Recipient};
    let (_dir, pool, run) = setup().await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let root = owned_root(&pool, "backups").await?;
    let good = recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string())).await?;
    recovery::complete_backup(&pool, &good).await?;
    let fence = restore::begin_restore(&pool, &good.backup_id, now() + 120_000).await?;
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: Recipient::Principal {
                run_id: run,
                principal_id: "revoked-during-restore".into(),
            },
            source_name: "proposal_review_a".into(),
            allowed: false,
        }],
    )
    .await?;
    let mut tx = begin_repository_transaction(&pool, "review_storage.backup_finish").await?;
    assert!(
        restore::validate_restore_tx(&mut tx, &fence).await.is_err(),
        "policy changed after restore began"
    );
    tx.rollback().await?;
    sqlx::query("UPDATE review_storage_backup_windows SET deadline_ms=0 WHERE backup_id=$1")
        .bind(&fence.restore_id)
        .execute(&pool)
        .await?;
    step(&pool).await?;
    let state: String =
        sqlx::query_scalar("SELECT state FROM review_storage_backup_windows WHERE backup_id=$1")
            .bind(&fence.restore_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(state, "failed");
    assert_eq!(storage::route(&pool, run).await?.state, "held");
    Ok(())
}

async fn seed_restore_reconciliation_window(
    pool: &PgPool,
    state: &str,
    marker: Option<&str>,
    deadline: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO review_storage_backup_windows(backup_id,state,started_at_ms,deadline_ms,frontier,destination,error_code) VALUES('reconcile-fixture',$1,0,$2,0,'unused-reconcile-fixture',$3)")
        .bind(state).bind(deadline).bind(marker).execute(pool).await?;
    Ok(())
}

async fn observe_restore_reconciliation_queue(
    writer: &crate::writer::DbWriter,
    task: &tokio::task::JoinHandle<Result<()>>,
    held_depth: i64,
) -> Result<bool> {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if writer.heartbeat.snapshot().total_queued > held_depth {
                return true;
            }
            if task.is_finished() {
                return false;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .map_err(Into::into)
}

async fn restore_reconciliation_rows(pool: &PgPool) -> Result<String> {
    Ok(sqlx::query_scalar("SELECT COALESCE(json_agg(json_build_object('backup_id',backup_id,'state',state,'deadline_ms',deadline_ms,'frontier',frontier,'destination',destination,'manifest_json',manifest_json,'error_code',error_code) ORDER BY backup_id)::text,'[]') FROM review_storage_backup_windows")
        .fetch_one(pool).await?)
}

#[tokio::test]
async fn restore_reconciliation_idle_turn_skips_writer() -> Result<()> {
    for (state, marker) in [
        (None, None),
        (Some("backup_freezing"), None),
        (Some("capturing"), None),
        (Some("verifying"), None),
        (Some("verified"), Some("restore_in_progress")),
        (Some("failed"), Some("restore_in_progress")),
        (Some("cancelled"), Some("restore_in_progress")),
    ] {
        let (_dir, pool, _run) = setup().await?;
        if let Some(state) = state {
            seed_restore_reconciliation_window(&pool, state, marker, 0).await?;
        }
        let before = restore_reconciliation_rows(&pool).await?;
        let writer = crate::writer::shared_writer_for(&pool).await.unwrap();
        let held = begin_repository_transaction(&pool, "review_storage.backup_finish").await?;
        let held_depth = writer.heartbeat.snapshot().total_queued;
        let task_pool = pool.clone();
        let task = tokio::spawn(async move { restore::reconcile_restore(&task_pool).await });
        let queued = observe_restore_reconciliation_queue(&writer, &task, held_depth).await?;
        let finished_while_held = task.is_finished();
        held.rollback().await?;
        task.await??;
        let barrier = begin_repository_transaction(&pool, "review_storage.backup_finish").await?;
        barrier.commit().await?;
        let after = restore_reconciliation_rows(&pool).await?;
        writer.shutdown().await;
        pool.close().await;
        assert_eq!(before, after, "idle reconciliation changed persisted history");
        assert!(
            !queued && finished_while_held,
            "idle restore reconciliation admitted writer work: state={state:?}, marker={marker:?}, queued={queued}, finished_while_held={finished_while_held}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn restore_reconciliation_expires_every_active_restore_phase() -> Result<()> {
    for state in ["backup_freezing", "capturing", "verifying"] {
        let (_dir, pool, _run) = setup().await?;
        seed_restore_reconciliation_window(&pool, state, Some("restore_in_progress"), 0).await?;
        let writer = crate::writer::shared_writer_for(&pool).await.unwrap();
        let held = begin_repository_transaction(&pool, "review_storage.backup_finish").await?;
        let held_depth = writer.heartbeat.snapshot().total_queued;
        let task_pool = pool.clone();
        let task = tokio::spawn(async move { restore::reconcile_restore(&task_pool).await });
        let queued = observe_restore_reconciliation_queue(&writer, &task, held_depth).await?;
        held.rollback().await?;
        task.await??;
        let row: (String, String, i64) = sqlx::query_as(
            "SELECT state,error_code,deadline_ms FROM review_storage_backup_windows WHERE backup_id='reconcile-fixture'",
        ).fetch_one(&pool).await?;
        writer.shutdown().await;
        pool.close().await;
        assert!(queued, "expired {state} restore skipped writer ownership");
        assert_eq!(row, ("failed".into(), "operating_budget_exceeded".into(), 0));
    }
    Ok(())
}

#[tokio::test]
async fn restore_reconciliation_retains_live_owner_and_fails_orphan() -> Result<()> {
    let (_dir, pool, _run) = setup().await?;
    let deadline = now() + 120_000;
    seed_restore_reconciliation_window(&pool, "capturing", Some("restore_in_progress"), deadline).await?;
    let management = storage::cleanup::lifecycle_lock(&pool, "management").await?;
    let before = restore_reconciliation_rows(&pool).await?;
    restore::reconcile_restore(&pool).await?;
    assert_eq!(restore_reconciliation_rows(&pool).await?, before);
    drop(management);
    restore::reconcile_restore(&pool).await?;
    let row: (String, String, i64) = sqlx::query_as(
        "SELECT state,error_code,deadline_ms FROM review_storage_backup_windows WHERE backup_id='reconcile-fixture'",
    ).fetch_one(&pool).await?;
    crate::writer::shared_writer_for(&pool).await.unwrap().shutdown().await;
    pool.close().await;
    assert_eq!(row, ("failed".into(), "restore_interrupted".into(), deadline));
    Ok(())
}

#[tokio::test]
async fn restore_reconciliation_rechecks_queued_commit_and_rollback() -> Result<()> {
    for commit in [true, false] {
        let (_dir, pool, _run) = setup().await?;
        seed_restore_reconciliation_window(&pool, "verifying", Some("restore_in_progress"), 0).await?;
        let management = storage::cleanup::lifecycle_lock(&pool, "management").await?;
        let writer = crate::writer::shared_writer_for(&pool).await.unwrap();
        let mut held = begin_repository_transaction(&pool, "review_storage.backup_finish").await?;
        let held_depth = writer.heartbeat.snapshot().total_queued;
        let task_pool = pool.clone();
        let task = tokio::spawn(async move { restore::reconcile_restore(&task_pool).await });
        let queued = observe_restore_reconciliation_queue(&writer, &task, held_depth).await?;
        let replacement_deadline = now() + 120_000;
        sqlx::query("UPDATE review_storage_backup_windows SET deadline_ms=$1 WHERE backup_id='reconcile-fixture'")
            .bind(replacement_deadline).execute(&mut **held).await?;
        if commit { held.commit().await?; } else { held.rollback().await?; }
        task.await??;
        let row: (String, String, i64) = sqlx::query_as(
            "SELECT state,error_code,deadline_ms FROM review_storage_backup_windows WHERE backup_id='reconcile-fixture'",
        ).fetch_one(&pool).await?;
        drop(management);
        writer.shutdown().await;
        pool.close().await;
        assert!(queued, "potentially expirable restore skipped the actual writer");
        let expected = if commit {
            ("verifying".into(), "restore_in_progress".into(), replacement_deadline)
        } else {
            ("failed".into(), "operating_budget_exceeded".into(), 0)
        };
        assert_eq!(row, expected, "writer failed to re-read committed restore state");
    }
    Ok(())
}

#[tokio::test]
async fn restore_reconciliation_idle_quarantine_and_stopped_worker_preserve_history() -> Result<()> {
    let (_dir, pool, run) = setup().await?;
    sqlx::query("INSERT INTO review_source_quarantine VALUES($1,'unconfined_provider_source_conflict')")
        .bind(run.to_string()).execute(&pool).await?;
    let before = restore_reconciliation_rows(&pool).await?;
    let writer = crate::writer::shared_writer_for(&pool).await.unwrap();
    // Quarantine must reject writer admission. Hold the actual execution
    // frontier instead so a reconciliation write would have to wait.
    assert!(begin_repository_transaction(&pool, "review_storage.backup_finish").await.is_err());
    let mut held = pool.begin().await?;
    sqlx::query("SELECT 1 FROM public.execution_frontiers
         WHERE store_id=current_setting('chainworks.store_id') FOR UPDATE")
        .fetch_one(&mut *held).await?;
    let held_depth = writer.heartbeat.snapshot().total_queued;
    let task_pool = pool.clone();
    let task = tokio::spawn(async move { restore::reconcile_restore(&task_pool).await });
    let queued = observe_restore_reconciliation_queue(&writer, &task, held_depth).await?;
    let finished_while_held = task.is_finished();
    held.rollback().await?;
    task.await??;
    let (stop, stopped) = tokio::sync::watch::channel(true);
    run_worker(pool.clone(), stopped).await;
    drop(stop);
    let after = restore_reconciliation_rows(&pool).await?;
    let quarantines: i64 = sqlx::query_scalar("SELECT count(*) FROM review_source_quarantine")
        .fetch_one(&pool).await?;
    writer.shutdown().await;
    pool.close().await;
    assert!(!queued && finished_while_held, "idle quarantined history scheduled writer work");
    assert_eq!(before, after);
    assert_eq!(quarantines, 1);
    Ok(())
}
