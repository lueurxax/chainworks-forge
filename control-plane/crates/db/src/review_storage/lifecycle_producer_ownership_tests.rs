use super::*;
use crate::review_storage::publication::physical_pause;
use domain::ids::RunId;
use std::time::Duration;

struct Release(Arc<physical_pause::Pause>);
impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

async fn attempt(
    pool: &PgPool,
    run: RunId,
    stage: &str,
    name: &str,
    body: &str,
    commit: bool,
) -> Result<()> {
    let values = BTreeMap::from([(name.to_owned(), body.to_owned())]);
    let req = CommitOutputs {
        run_id: run,
        stage_execution_id: stage,
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "original",
        inputs: &[],
        outputs: &values,
    };
    if commit {
        assert_eq!(outputs::commit(pool, &req).await?, 1);
    } else {
        outputs::prepare(pool, &req).await?;
    }
    Ok(())
}
async fn terminal(pool: &PgPool, id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_storage_cleanup WHERE candidate_id=$1 AND state='deleted')").bind(id).fetch_one(pool).await?)
}
async fn finish_after_restart(pool: &PgPool, id: &str) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !terminal(pool, id).await? {
            step(pool).await?;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Paused {
    Written,
    Locked,
    QueuedPostgres,
}
async fn racing_producer(paused: Paused, cancel: bool) -> Result<()> {
    let (dir, pool, run) = super::super::super::tests::setup().await?;
    let pg = fixture_pg(&pool).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage_id = stage(&pool, run).await?;
    let name = "proposal_review_old";
    let body = "same bytes for original-key retry";
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let gate = physical_pause::on(match paused {
        Paused::Written => format!("written:{run}"),
        Paused::Locked => format!("locked:{run}"),
        Paused::QueuedPostgres => run.to_string(),
    });
    let _release = Release(gate.clone());
    let oldpool = pool.clone();
    let oldstage = stage_id.clone();
    let old = tokio::spawn(async move {
        let values = BTreeMap::from([(name.to_owned(), body.to_owned())]);
        let req = CommitOutputs {
            run_id:run, stage_execution_id:&oldstage, agent_execution_id:None,
            expected_generation:0, idempotency_key:"original", inputs:&[], outputs:&values,
        };
        let prepared = outputs::prepare(&oldpool, &req).await?;
        anyhow::Ok(prepared.confirmed_replay())
    });
    tokio::time::timeout(Duration::from_secs(3), gate.entered()).await?;
    let (id, json): (String, String) = sqlx::query_as(
        "SELECT candidate_id,manifest_json FROM review_storage_candidates WHERE run_id=$1",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    let manifest: storage::Manifest = serde_json::from_str(&json)?;
    let path = bodies::path(&root, &manifest.outputs[name])?;
    // No local installation exists, including while COMMIT is pending.
    assert!(!path.exists());
    crate::pg_fixture::interrupt_epoch(&pool,run).await?;
    // The reservation and new physical body commit before acceptance.
    // Acceptance needs exclusive command admission, so waiting for it here
    // would first time out the old producer and make the race vacuous.
    attempt(&pool, run, &stage_id, name, body, false).await?;
    anyhow::ensure!(!old.is_finished(), "producer expired before reservation was displaced");
    // The restarted collector reads the committed replacement from fresh
    // PostgreSQL connections while the original producer is still physically live.
    let collector = crate::session_store::peer(&pool,4).await?;
    if cancel {
        old.abort();
    }
    let db = collector.clone();
    let gc_id = id.clone();
    let mut task = tokio::spawn(async move {
        // Exercise the exact displaced candidate. An unrelated idle or
        // backed-off job must not be mistaken for this producer's fence.
        assert!(cleanup::mark_candidate(&db, &gc_id).await?);
        cleanup::finish_candidate(&db, &gc_id).await
    });
    if paused != Paused::QueuedPostgres {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let waiting: bool = sqlx::query_scalar("SELECT EXISTS(
                  SELECT FROM pg_locks waiter JOIN pg_locks owner
                      USING (database,locktype,classid,objid,objsubid)
                  WHERE waiter.locktype='advisory' AND owner.granted AND NOT waiter.granted
                    AND owner.pid=ANY(pg_blocking_pids(waiter.pid))
                    AND owner.classid::bigint=(hashtextextended($1,115008)>>32 & 4294967295)
                    AND owner.objid::bigint=(hashtextextended($1,115008) & 4294967295))")
                    .bind(&id).fetch_one(&pg).await?;
                if waiting { break anyhow::Ok(()); }
                if task.is_finished() {
                    (&mut task).await??;
                    anyhow::bail!("collector finished without a live producer lock, old_done={} written={}",
                                  old.is_finished(), paused == Paused::Written);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await??;
    }
    let terminal_while_paused = terminal(&collector, &id).await?;
    gate.release();
    task.await??;
    let old_result = old.await;
    if cancel {
        assert!(old_result.unwrap_err().is_cancelled());
    } else {
        assert!(old_result?.is_err(), "displaced producer returned a fresh preparation");
    }
    finish_after_restart(&collector, &id).await?;
    assert_eq!(outputs::current_generation(&collector, run).await?, 0);
    attempt(&pool, run, &stage_id, name, body, true).await?;
    let pg_remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_candidates WHERE candidate_id=$1")
            .bind(&id)
            .fetch_one(&pg)
            .await?;
    let file_remaining = path.exists();
    eprintln!("written={} aborted={cancel} terminal_while_paused={terminal_while_paused} obsolete_pg={pg_remaining} obsolete_file={file_remaining}",
        paused==Paused::Written);
    assert_eq!(
        (pg_remaining, file_remaining),
        (0, false),
        "late physical work outlived terminal deletion"
    );
    if paused != Paused::QueuedPostgres {
        assert!(
            !terminal_while_paused,
            "GC finalized while old PostgreSQL transaction was physically owned"
        );
    }
    assert_eq!(
        outputs::read_at(&collector, run, name, 1)
            .await?
            .unwrap()
            .content,
        body
    );
    assert_eq!(outputs::current_generation(&collector, run).await?, 1);
    attempt(&pool, run, &stage_id, name, body, true).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rel008_postgres_writer_and_cancelled_waiter_keep_physical_ownership() -> Result<()> {
    racing_producer(Paused::Written, false).await?;
    racing_producer(Paused::Written, true).await?;
    racing_producer(Paused::Locked, false).await
}
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rel008_queued_pg_writer_rechecks_lease_after_server_lock() -> Result<()> {
    racing_producer(Paused::QueuedPostgres, false).await
}

/// Block the actual PostgreSQL backend inside durable COMMIT, abort the
/// caller, then observe the collector waiting on the same candidate lock.
async fn cancelled_commit(large: bool) -> Result<()> {
    let (dir, pool, run) = super::super::super::tests::setup().await?;
    let pg = fixture_pg(&pool).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage_id = stage(&pool, run).await?;
    let name = "proposal_review_commit";
    let body = if large {
        "oversized-transaction".repeat(32000)
    } else {
        "queued transaction".to_owned()
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let lock = (uuid::Uuid::new_v4().as_u128() % i32::MAX as u128) as i32;
    let ddl=format!("CREATE FUNCTION wait_{suffix}() RETURNS trigger LANGUAGE plpgsql AS
        $$ BEGIN
             IF EXISTS(SELECT FROM public.publication_candidates
                 WHERE candidate_id=NEW.candidate_id AND run_id=NEW.run_id AND route_epoch=1)
             THEN PERFORM pg_advisory_xact_lock_shared(115, {lock}); END IF;
             RETURN NULL;
           END $$;
        CREATE CONSTRAINT TRIGGER wait_{suffix} AFTER INSERT ON review_storage_candidates
        DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.run_id='{run}') EXECUTE FUNCTION wait_{suffix}()");
    sqlx::raw_sql(sqlx::AssertSqlSafe(ddl.as_str()))
        .execute(&pg)
        .await?;
    let mut blocker = pg.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(115,$1)")
        .bind(lock)
        .execute(&mut *blocker)
        .await?;
    let oldpool = pool.clone();
    let oldstage = stage_id.clone();
    let data = body.clone();
    let caller =
        tokio::spawn(async move { attempt(&oldpool, run, &oldstage, name, &data, false).await });
    tokio::time::timeout(Duration::from_secs(2),async{
        loop {
            let at_commit:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_locks l JOIN pg_stat_activity a USING(pid)
                WHERE l.locktype='advisory' AND l.classid=115 AND l.objid::bigint=$1 AND NOT l.granted AND a.query='COMMIT')")
                .bind(i64::from(lock)).fetch_one(&pg).await?;
            if at_commit {return Ok::<_,anyhow::Error>(());}
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await??;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let id: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    crate::pg_fixture::interrupt_epoch(&pool,run).await?;
    attempt(&pool, run, &stage_id, name, &body, true).await?;
    let collector = crate::session_store::peer(&pool,4).await?;
    let (gc_db, gc_id) = (collector.clone(), id.clone());
    let gc = tokio::spawn(async move { cleanup::finish_candidate(&gc_db, &gc_id).await });
    // pg_blocking_pids must identify the backend whose COMMIT is still in
    // flight. An unrelated wait or an unpolled cleanup future cannot pass.
    let waiting=tokio::time::timeout(Duration::from_secs(1),async {
        while !gc.is_finished() {
            let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity d JOIN pg_stat_activity p ON p.pid=ANY(pg_blocking_pids(d.pid))
                JOIN pg_locks l ON l.pid=p.pid WHERE p.query='COMMIT' AND d.wait_event='advisory' AND l.classid=115 AND l.objid::bigint=$1 AND NOT l.granted)")
                .bind(i64::from(lock)).fetch_one(&pg).await?;
            if waiting {return Ok::<_,anyhow::Error>(true);}
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(false)
    }).await??;
    let early_terminal = terminal(&collector, &id).await?;
    blocker.rollback().await?;
    gc.await??;
    finish_after_restart(&collector, &id).await?;
    let remains: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_candidates WHERE candidate_id=$1")
            .bind(&id)
            .fetch_one(&pg)
            .await?;
    let cleanup_ddl = format!(
        "DROP TRIGGER wait_{suffix} ON review_storage_candidates; DROP FUNCTION wait_{suffix}()"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(cleanup_ddl.as_str()))
        .execute(&pg)
        .await?;
    eprintln!("oversized={large} cancelled_inside_server_commit=true gc_waited_for_actual_committer={waiting} early_terminal={early_terminal} obsolete_pg={remains}");
    assert_eq!((waiting, early_terminal, remains), (true, false, 0));
    assert_eq!(
        outputs::read_at(&collector, run, name, 1)
            .await?
            .unwrap()
            .content,
        body
    );
    assert_eq!(outputs::current_generation(&collector, run).await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rel008_cancelled_pg_commit_keeps_server_ownership_for_queued_and_large_writes(
) -> Result<()> {
    cancelled_commit(false).await?;
    cancelled_commit(true).await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rel008_physical_readback_rejects_an_extra_body_and_retries_the_reservation() -> Result<()> {
    let (_dir, pool, run) = super::super::super::tests::setup().await?;
    let pg = fixture_pg(&pool).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage_id = stage(&pool, run).await?;
    let name = "proposal_review_exact";
    let body = decision_output(run, "one output and one remote decision");
    // Install the extra row after the server has processed the INSERT. A
    // comparison of RETURNING with the input cannot detect this mismatch.
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let ddl = format!(
        "CREATE FUNCTION extra_{suffix}() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN
              INSERT INTO public.review_storage_outputs
              (candidate_id,name,access_scope_id,sha256,size_bytes,mime_type,body)
              VALUES (NEW.candidate_id,'extra','unexpected',repeat('0',64),1,'text/plain','x');
              RETURN NULL;
            END $$;
         CREATE TRIGGER extra_{suffix} AFTER INSERT ON public.review_storage_candidates
         FOR EACH ROW WHEN (NEW.run_id='{run}') EXECUTE FUNCTION extra_{suffix}()"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(ddl.as_str())).execute(&pg).await?;
    let result = attempt(&pool, run, &stage_id, name, &body, false).await;
    let cleanup = format!(
        "DROP TRIGGER extra_{suffix} ON public.review_storage_candidates; DROP FUNCTION extra_{suffix}()"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(cleanup.as_str())).execute(&pg).await?;
    assert!(result.is_err(), "unexpected physical body was accepted");
    let id: String = sqlx::query_scalar(
        "SELECT candidate_id FROM public.publication_candidates WHERE run_id=$1 AND state='reserved'",
    )
    .bind(run.to_string())
    .fetch_one(&pg)
    .await?;
    let written: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.review_storage_candidates WHERE candidate_id=$1)",
    )
    .bind(&id)
    .fetch_one(&pg)
    .await?;
    assert!(!written);
    for _ in 0..2 {
        attempt(&pool, run, &stage_id, name, &body, false).await?;
    }
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM public.review_storage_outputs WHERE candidate_id=$1),
                (SELECT COUNT(*) FROM public.review_storage_decisions WHERE candidate_id=$1)",
    )
    .bind(&id)
    .fetch_one(&pg)
    .await?;
    assert_eq!(counts, (1, 1));
    assert_eq!(outputs::current_generation(&pool, run).await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rel008_physical_preparation_crosses_the_output_batch_boundary() -> Result<()> {
    let (_dir, pool, run) = super::super::super::tests::setup().await?;
    let pg = fixture_pg(&pool).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage_id = stage(&pool, run).await?;
    let values = (0..501)
        .map(|i| (format!("proposal_review_{i}"), format!("body-{i}")))
        .collect();
    let req = CommitOutputs {
        run_id: run,
        stage_execution_id: &stage_id,
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "two-batches",
        inputs: &[],
        outputs: &values,
    };
    outputs::prepare(&pool, &req).await?;
    let bodies: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.review_storage_outputs
         JOIN public.review_storage_candidates USING(candidate_id) WHERE run_id=$1",
    )
    .bind(run.to_string())
    .fetch_one(&pg)
    .await?;
    assert_eq!(bodies, 501);
    Ok(())
}
