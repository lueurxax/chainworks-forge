use super::*;
use crate::{session_store, writer};
use anyhow::Result;
use sqlx::PgPool;
use std::sync::atomic::Ordering;

mod invoke_enqueue;
mod invoke_session;
mod scheduling;

struct Fixture {
    _root: tempfile::TempDir,
    pool: PgPool,
    url: String,
    pg: PgPool,
    id: String,
}

async fn connect(url: &str, pg: &PgPool) -> Result<PgPool> {
    let pool = crate::pg_fixture::registered(url).await?;
    crate::pg_fixture::require_owner(&pool, pg.clone()).await?;
    Ok(pool)
}
impl Fixture {
    async fn new() -> Result<Self> {
        let pg = crate::pg_fixture::server().await?;
        let root = tempfile::tempdir()?;
        let url = format!("{}", root.path().join("control").display());
        let pool = connect(&url, &pg).await?;
        let id = get(&pool).unwrap().id.clone();
        Ok(Self {
            _root: root,
            pool,
            url,
            pg,
            id,
        })
    }

    async fn close(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.pool).await {
            writer.shutdown().await;
        }
        self.pool.close().await;
    }
    async fn finish(&self) -> Result<()> {
        self.close().await;
        self.pg.close().await;
        Ok(())
    }
    async fn command(&self) -> Result<()> {
        let mut tx =
            writer::begin_repository_transaction(&self.pool, "command.ResolveApproval").await?;
        sqlx::raw_sql(
            "INSERT INTO ideas(id,title,body,created_at) VALUES('51edc008-4770-4043-8852-3d30a9e33e20','title','test','2026-12-14T01:00:00Z');
             INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state)
              VALUES('51edc008-4770-4043-8852-3d30a9e33e21','51edc008-4770-4043-8852-3d30a9e33e20','running','wf','wf','unused','unused','2026-12-14T01:00:00Z','review');
             INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES('51edc008-4770-4043-8852-3d30a9e33e22','51edc008-4770-4043-8852-3d30a9e33e21','review','pending','2026-12-14T01:00:00Z');
             UPDATE approvals SET decision='granted', decided_at='2026-12-14T01:00:00Z' WHERE id='51edc008-4770-4043-8852-3d30a9e33e22';
             INSERT INTO command_journal(id,command_type,payload_json,result_status,run_id,created_at,completed_at)
              VALUES('51edc008-4770-4043-8852-3d30a9e33e23','ResolveApproval',jsonb_build_object('v',2)::text,'completed','51edc008-4770-4043-8852-3d30a9e33e21','2026-12-14T01:00:00Z','2026-12-14T01:00:00Z');
             INSERT INTO command_idempotency(principal_id,request_id,command,intent_hash,lease_generation,lease_state,
              acquired_at,expires_at,committed_at,outcome_json)
              VALUES('alice','51edc008-4770-4043-8852-3d30a9e33e25','ResolveApproval','hash',1,'committed','2026-12-14T01:00:00Z','2026-12-15T01:00:00Z','2026-12-14T01:00:00Z','{}');
             ")
            .execute(&mut **tx).await?;
        let at = "2026-12-14T01:00:00Z".parse()?;
        let run = "51edc008-4770-4043-8852-3d30a9e33e21".parse()?;
        crate::repos::work_items::enqueue_coupled(
            &mut tx,
            &crate::work_item::WorkItem {
                id: "51edc008-4770-4043-8852-3d30a9e33e24".into(),
                kind: crate::work_item::WorkItemKind::AdvanceRun,
                payload_json: serde_json::json!({"run_id":run}).to_string(),
                status: crate::work_item::WorkItemStatus::Pending,
                run_id: Some(run),
                stage_id: None,
                created_at: at,
                scheduled_at: at,
                attempt_count: 0,
                last_error: None,
            },
        )
        .await?;
        tx.commit().await
    }
    async fn remote(&self) -> Result<(i64, i64)> {
        Ok(sqlx::query_as("SELECT COUNT(*),COUNT(DISTINCT stamp) FROM (
              SELECT xmin::TEXT AS stamp FROM public.publication_guards WHERE store_id=$1
               AND (relation='control_command_journal' AND identity='51edc008-4770-4043-8852-3d30a9e33e23' AND facts->>'result_status'='completed'
                 OR relation='control_approvals' AND identity='51edc008-4770-4043-8852-3d30a9e33e22' AND facts->>'decision'='granted'
                 OR relation='control_command_idempotency' AND facts->>'request_id'='51edc008-4770-4043-8852-3d30a9e33e25')
              UNION ALL SELECT xmin::TEXT FROM public.work_items WHERE store_id=$1 AND id='51edc008-4770-4043-8852-3d30a9e33e24'
            ) AS recorded").bind(&self.id).fetch_one(&self.pg).await?)
    }
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn one_owner_commit_for_receipt_decision_and_continuation() -> Result<()> {
    let f = Fixture::new().await?;
    f.command().await?;
    assert_eq!(f.remote().await?, (4, 1));
    assert!(f.command().await.is_err());
    assert_eq!(f.remote().await?, (4, 1));
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn no_local_decision_when_postgres_rejects() -> Result<()> {
    let f = Fixture::new().await?;
    sqlx::query("UPDATE public.execution_frontiers SET token=REPEAT('!',32) WHERE store_id=$1")
        .bind(&f.id)
        .execute(&f.pg)
        .await?;
    assert!(f.command().await.is_err());
    assert_eq!(f.remote().await?, (0, 0));
    let local: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM approvals)+(SELECT COUNT(*) FROM command_journal)
        +(SELECT COUNT(*) FROM work_items)+(SELECT COUNT(*) FROM command_idempotency)",
    )
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(local, 0);
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn restart_after_owner_commit_requires_no_projection_consumer() -> Result<()> {
    let mut f = Fixture::new().await?;
    f.command().await?;
    assert_eq!(f.remote().await?, (4, 1));
    for _ in 0..2 {
        f.close().await;
        f.pool = connect(&f.url, &f.pg).await?;
        let exact:i64=sqlx::query_scalar("SELECT COUNT(*) FROM command_journal c
            JOIN approvals a USING(run_id)
            WHERE c.id='51edc008-4770-4043-8852-3d30a9e33e23' AND c.payload_json=jsonb_build_object('v',2)::text AND EXISTS(SELECT 1 FROM work_items WHERE kind='advance_run' AND run_id=c.run_id) AND a.decision='granted'").fetch_one(&f.pool).await?;
        assert_eq!(exact, 1);
        assert_eq!(f.remote().await?, (4, 1));
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn rolled_back_intent_does_not_hold_or_hide_a_later_commit() -> Result<()> {
    let f = Fixture::new().await?;
    let mut tx = writer::begin_repository_transaction(&f.pool, "command.RetryStage").await?;
    sqlx::raw_sql("SAVEPOINT tentative;
       INSERT INTO work_items(id,kind,status,payload_json,created_at,scheduled_at,attempt_count)
        VALUES('51edc008-4770-4043-8852-3d30a9e33e26','advance_run','pending','{}','2026-12-14T01:00:00Z','2026-12-14T01:00:00Z',0);
       ROLLBACK TO tentative; RELEASE tentative;").execute(&mut **tx).await?;
    tx.commit().await?;
    assert!(!get(&f.pool).unwrap().authority.pending());
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let pg =
        tokio::time::timeout(std::time::Duration::from_secs(2), native::begin(&f.pool)).await??;
    drop(pg);
    drop(held);
    f.command().await?;
    let mut tx =
        writer::begin_repository_transaction(&f.pool, "review_source_access.configure").await?;
    sqlx::query(
        "INSERT INTO review_source_access_policies(run_id,version,rules_json,updated_at)
        VALUES('51edc008-4770-4043-8852-3d30a9e33e21',1,'[]','2026-12-14T01:00:00Z')",
    )
    .execute(&mut **tx)
    .await?;
    tx.commit().await?;
    let changed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.publication_guards
        WHERE store_id=$1 AND relation='review_source_access_policies' AND identity='51edc008-4770-4043-8852-3d30a9e33e21'
          AND facts->>'version'='1') AND NOT EXISTS(SELECT 1 FROM public.work_items WHERE store_id=$1 AND id='51edc008-4770-4043-8852-3d30a9e33e26')")
        .bind(&f.id).fetch_one(&f.pg).await?;
    assert!(changed);
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn connection_without_installed_owner_refuses_writes() -> Result<()> {
    let mut f = Fixture::new().await?;
    // A second pool may have authenticated connections but no application
    // slot, registered writer, or authority to submit a control mutation.
    let raw = f
        .pool
        .options()
        .clone()
        .connect_with((*f.pool.connect_options()).clone())
        .await?;
    let owner = std::mem::replace(&mut f.pool, raw);
    assert!(native::writer(&f.pool).await.is_err());
    assert!(f.command().await.is_err());
    let mut tx = f.pool.begin().await?;
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES('temp','title','test','2026-12-14T01:00:00Z')")
        .execute(&mut *tx).await?;
    assert!(commit(&f.pool, tx).await.is_err());
    let local: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ideas")
        .fetch_one(&f.pool)
        .await?;
    assert_eq!(local, 0);
    owner.close().await;
    assert_eq!(f.remote().await?, (0, 0));
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn aborted_replace_restores_text_binary_and_deleted_row() -> Result<()> {
    let mut f = Fixture::new().await?;
    let table = format!("public.fixture_summary_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE TABLE {table} (k TEXT PRIMARY KEY, summary TEXT NOT NULL, data bytea);
       INSERT INTO {table} VALUES ('original','{{}}',decode('01','hex')),('other','{{}}',decode('02','hex'))")))
       .execute(&f.pg).await?;
    for commit in [false, true] {
        let mut tx = writer::begin_repository_transaction(&f.pool, "command.RetryStage").await?;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE k='other';
            INSERT INTO {table} VALUES ('original',jsonb_build_object('v',2)::text,decode('00ff','hex'))
            ON CONFLICT(k) DO UPDATE SET summary=excluded.summary,data=excluded.data;
            INSERT INTO ideas(id,title,body,created_at) VALUES('replace','title','test','2026-12-14T01:00:00Z')")))
            .execute(&mut **tx).await?;
        if commit {
            tx.commit().await?;
        } else {
            drop(tx);
        }
        f.close().await;
        f.pool = connect(&f.url, &f.pg).await?;
        let rows: Vec<(String, Vec<u8>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT summary,data FROM {table} ORDER BY k")))
                .fetch_all(&f.pool)
                .await?;
        let recorded: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ideas WHERE id='replace')")
                .fetch_one(&f.pool)
                .await?;
        assert_eq!(recorded, commit);
        if commit {
            assert_eq!(rows, vec![(r#"{"v": 2}"#.into(), vec![0, 255])]);
        } else {
            assert_eq!(rows, vec![("{}".into(), vec![1]), ("{}".into(), vec![2])]);
        }
    }
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP TABLE {table}")))
        .execute(&f.pg)
        .await?;
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn restore_waits_for_live_reader_without_discarding_guards() -> Result<()> {
    use std::time::Duration;
    let f = Fixture::new().await?;
    let mut tx = writer::begin_repository_transaction(&f.pool, "review_storage.reader_pin").await?;
    sqlx::query("INSERT INTO review_storage_reader_pins VALUES ('live','accepted',$1), ('expired','accepted',0)")
        .bind(chrono::Utc::now().timestamp_millis() + 60_000)
        .execute(&mut **tx).await?;
    tx.commit().await?;

    let cut = crate::review_storage::lifecycle::restore::drain_readers(
        &f.pool,
        chrono::Utc::now().timestamp_millis() + 4000,
    );
    tokio::pin!(cut);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut cut)
            .await
            .is_err(),
        "snapshot captured a live reader"
    );
    let (permit, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::try_join!(
            cut,
            crate::review_storage::cleanup::release_reader(&f.pool, "live")
        )
    })
    .await??;
    permit.commit().await?;
    let pins: Vec<String> = sqlx::query_scalar("SELECT identity FROM public.publication_guards WHERE store_id=$1 AND relation='review_storage_reader_pins'")
        .bind(&f.id).fetch_all(&f.pg).await?;
    assert!(pins.is_empty());
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn continuous_cut_keeps_prior_rows_and_objects_while_commands_commit() -> Result<()> {
    use crate::{review_storage::cleanup, session_store::backup};
    let f = Fixture::new().await?;
    let store = get(&f.pool).unwrap();
    let owner = backup::native::Owner::fresh(f.id.parse()?)?;
    let objects = cleanup::archive_objects(&store.body_root).await?;
    let operator = cleanup::operator_objects(&store.body_root).await?;
    let mut pin = backup::ExecutionPin::acquire(&f.pg, &f.id).await?;
    let cut = pin.pin_snapshot().await?;
    // Commit after the cut and before even the first inventory read.
    tokio::time::timeout(std::time::Duration::from_secs(5), f.command()).await??;
    assert_eq!(f.remote().await?, (4, 1));
    let image = backup::native::capture_locked(cut, &owner).await?;
    assert!(!image.tables["publication_guards"].iter()
        .any(|r| r["relation"] == "control_command_journal"));
    backup::verify_temporary(&f.pg, &image).await?;
    pin.confirm().await?;
    assert!(cleanup::deletion_permit(&store.body_root).await.is_err());
    pin.release().await?;
    drop(objects);
    assert!(cleanup::deletion_permit(&store.body_root).await.is_err());
    drop(operator);
    let deleting = cleanup::deletion_permit(&store.body_root).await?;
    assert!(cleanup::archive_objects(&store.body_root).await.is_err());
    assert!(cleanup::operator_objects(&store.body_root).await.is_err());
    let other = cleanup::deletion_permit(&store.body_root).await?;
    drop(deleting);
    assert!(cleanup::operator_objects(&store.body_root).await.is_err());
    drop(other);
    f.finish().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn backup_cut_excludes_interleaved_control_commits() -> Result<()> {
    use crate::session_store::backup;
    let f = Fixture::new().await?;
    let mut pin = backup::ExecutionPin::acquire(&f.pg, &f.id).await?;
    let owner = backup::native::Owner::fresh(f.id.parse()?)?;
    let command = f.command();
    tokio::pin!(command);
    let waited = tokio::time::timeout(std::time::Duration::from_millis(300), &mut command).await;
    assert!(
        waited.is_err(),
        "control writer crossed backup cut: {waited:?}"
    );
    let mut read = pin.read().await?;
    let image = backup::native::capture_locked(&mut read, &owner).await?;
    assert!(!image.tables["publication_guards"]
        .iter()
        .any(|r| r["relation"] == "control_command_journal"));
    read.rollback().await?;
    backup::verify_temporary(&f.pg, &image).await?;
    pin.confirm().await?;
    pin.release().await?;
    tokio::time::timeout(std::time::Duration::from_secs(5), &mut command).await??;
    assert_eq!(f.remote().await?, (4, 1));
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn private_read_waits_for_inflight_control_but_rejects_lost_commit() -> Result<()> {
    use crate::repos::workflow_outputs;
    use std::time::Duration;
    let f = Fixture::new().await?;
    let store = get(&f.pool).unwrap();
    let mut block = f.pg.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(&f.id)
        .execute(&mut *block)
        .await?;
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *block)
        .await?;
    let run = domain::ids::RunId::new();
    let read = || workflow_outputs::read_submission(&f.pool, run, "stage", "agent");
    let provider = || crate::repos::provider_sessions::find_by_id(&f.pool, "session");
    let probe =
        async {
            tokio::time::timeout(Duration::from_secs(2), async {
                while !sqlx::query_scalar::<_,bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))"
            ).bind(blocker).fetch_one(&f.pg).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            })
            .await?;
            let r = read();
            let session = provider();
            tokio::pin!(r, session);
            let (early, session_early) = tokio::join!(
                tokio::time::timeout(Duration::from_millis(75), &mut r),
                tokio::time::timeout(Duration::from_millis(75), &mut session),
            );
            block.rollback().await?;
            ensure!(
                session_early.is_err(),
                "session read did not wait for the control commit: {session_early:?}"
            );
            ensure!(tokio::time::timeout(Duration::from_secs(2), &mut session)
                .await??
                .is_none());
            ensure!(
                early.is_err(),
                "read did not wait for the control commit: {early:?}"
            );
            ensure!(tokio::time::timeout(Duration::from_secs(2), &mut r)
                .await??
                .is_none());
            Ok::<_, anyhow::Error>(())
        };
    let (result, observed) = tokio::join!(f.command(), probe);
    result?;
    observed?;
    assert_eq!(f.remote().await?, (4, 1));
    // With no active writer, an unknown result must block the same read.
    store
        .authority
        .native
        .uncertain
        .store(true, Ordering::Release);
    assert_eq!(
        read().await.unwrap_err().to_string(),
        "publication_outcome_unknown"
    );
    assert_eq!(
        provider().await.unwrap_err().to_string(),
        "publication_outcome_unknown"
    );
    assert!(native::visible(&f.pool).await.is_err());
    f.close().await;
    let new_owner = connect(&f.url, &f.pg).await?;
    assert!(
        workflow_outputs::read_submission(&new_owner, run, "stage", "agent")
            .await?
            .is_none()
    );
    new_owner.close().await;
    f.finish().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn guard_change_rejects_stale_prior_and_extra_fields_without_moving_frontier() -> Result<()> {
    use serde_json::json;
    let f = Fixture::new().await?;
    f.command().await?;
    let read = || {
        sqlx::query_as::<_, (String, i64, String, String)>(
            "SELECT s.import_sha256, f.applied_seq, f.token, (to_jsonb(g) - 'store_id')::text
         FROM public.execution_frontiers f JOIN public.session_stores s USING(store_id)
         JOIN public.publication_guards g USING(store_id)
         WHERE s.store_id=$1 AND g.relation='review_source_access_policies'",
        )
        .bind(&f.id)
        .fetch_one(&f.pg)
    };
    let initial = read().await?;
    let (digest, seq, token, body) = &initial;
    let original: serde_json::Value = serde_json::from_str(body)?;
    let mut stale = original.clone();
    stale["facts"]["version"] = json!(-1);
    let mut extra = original.clone();
    extra["store_id"] = json!(f.id);
    for (prior, target, reason) in [
        (stale, original.clone(), "execution_precondition_failed"),
        (original, extra, "execution_after_image_invalid"),
    ] {
        let rows = json!([[
            seq + 1,
            "12345678901234567890123456789012",
            "publication_guards",
            prior,
            target
        ],[
            seq + 2,
            "12345678901234567890123456789013",
            "publication_guards",
            null,
            {"identity":"51edc008-4770-4043-8852-3d30a9e33e21",
             "relation":"control_review_source_access_policies",
             "facts":{"run_id":"51edc008-4770-4043-8852-3d30a9e33e21","version":1,"rules_json":"[]"}}
        ]]);
        let err = sqlx::query("SELECT public.commit_execution($1,$2,$3,$4,$5::jsonb)")
            .bind(&f.id)
            .bind(digest)
            .bind(seq)
            .bind(token)
            .bind(rows.to_string())
            .execute(&f.pool)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(reason), "{err}");
        assert_eq!(read().await?, initial);
    }
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn owner_rechecks_pending_checkpoint_at_commit_after_operator_admission() -> Result<()> {
    let f = Fixture::new().await?;
    f.command().await?;
    let run = "51edc008-4770-4043-8852-3d30a9e33e21";
    let mut setup =
        writer::begin_repository_transaction(&f.pool, "approval.enter_manual_gate").await?;
    sqlx::query("UPDATE runs SET status='waiting_approval' WHERE id=$1")
        .bind(run)
        .execute(&mut **setup)
        .await?;
    setup.commit().await?;

    let actor = writer::shared_writer_for(&f.pool).await.context("writer")?;
    let mut tx = actor
        .begin_run_command(
            writer::class_a_operation(
                "command.ResolveApproval",
                crate::write_class::WriteLane::OperatorCommand,
                "checkpoint",
            ),
            "command.ResolveApproval",
            run.parse()?,
        )
        .await?;
    sqlx::query("UPDATE runs SET status='running' WHERE id=$1")
        .bind(run)
        .execute(&mut **tx)
        .await?;
    // A previous connection whose commit response was lost has just
    // finished after the process-local permit and the command precheck.
    sqlx::query("INSERT INTO public.run_progress(store_id,run_id,revision,run_status,current_state,published_at)
                 VALUES($1,$2,1,'waiting_approval','review','2026-12-14T01:00:00Z')")
        .bind(&f.id).bind(run).execute(&f.pg).await?;
    assert!(tx.commit().await.is_err(), "pending export lost its source");
    let intact: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.publication_guards WHERE store_id=$1 AND identity=$2
         AND relation IN ('runs','control_runs') AND facts->>'status'='waiting_approval'",
    )
    .bind(&f.id)
    .bind(run)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(intact, 2);
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn native_audit_keeps_checkpoint_and_budgets_off_the_local_writer() -> Result<()> {
    use crate::repos::audit_log::{
        self as audit, tests::make_entry as record, AuditIntegrityState,
    };

    let mut f = Fixture::new().await?;
    let mut tx = writer::begin_repository_transaction(&f.pool, "command.ResolveApproval").await?;
    audit::append_tx(&mut tx, &record("second-lexically", "begin")).await?;
    tx.commit().await?;
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        let mut row = record("first-lexically", "event");
        row.payload = r#"{"note":"этап"}"#;
        audit::append(&f.pool, &row).await?;
        row.transport = "unknown";
        row.id = "invalid";
        assert!(audit::append(&f.pool, &row).await.is_err());
        let health = audit::health_snapshot(&f.pool).await?;
        assert_eq!(health.row_count, 2);
        assert!(health.writable && health.payload_used_bytes >= row.payload.len() as i64);
        assert_eq!(health.cleanup_protected_row_count, 2);
        assert_eq!(
            audit::verify_latest_checkpoint(&f.pool).await,
            AuditIntegrityState::NoCheckpoints
        );
        assert!(!audit::write_checkpoint_if_needed(&f.pool).await?);
        let (a, b) = tokio::try_join!(
            audit::write_checkpoint_if_non_empty(&f.pool),
            audit::write_checkpoint_if_non_empty(&f.pool)
        )?;
        assert_ne!(a, b, "a single window has only one checkpoint");
        assert_eq!(
            audit::verify_latest_checkpoint(&f.pool).await,
            AuditIntegrityState::Verified
        );
        let health = audit::health_snapshot(&f.pool).await?;
        assert_eq!(health.latest_checkpoint_seq, Some(1));
        assert_eq!(health.cleanup_eligible_row_count, 0);
        assert_eq!(health.cleanup_protected_row_count, 2);
        anyhow::Ok(())
    })
    .await??;
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let local: (String, String, i64) = sqlx::query_as(
        "SELECT covered_start_id,covered_end_id,covered_row_count
       FROM audit_log_checkpoints WHERE checkpoint_seq=1",
    )
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(
        local,
        ("second-lexically".into(), "first-lexically".into(), 2)
    );
    assert_eq!(
        audit::verify_latest_checkpoint(&f.pool).await,
        AuditIntegrityState::Verified
    );
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        assert_eq!(
            audit::delete_old_rows(&f.pool).await?,
            0,
            "latest proof retained"
        );
        assert_eq!(
            audit::health_snapshot(&f.pool)
                .await?
                .half_open_probe_success_count,
            3
        );
        assert!(audit::write_checkpoint_if_non_empty(&f.pool).await?);
        assert_eq!(audit::delete_old_rows(&f.pool).await?, 2);
        assert_eq!(
            audit::verify_latest_checkpoint(&f.pool).await,
            AuditIntegrityState::Verified
        );
        anyhow::Ok(())
    })
    .await??;
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let retained: (i64, i64) = sqlx::query_as(
        "SELECT count(*),(SELECT count(*) FROM audit_log_checkpoints) FROM audit_log",
    )
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(retained, (3, 2));
    let mut invalid = f.pg.begin().await?;
    let stamp: String = sqlx::query_scalar(
        "SELECT identity FROM public.publication_guards WHERE store_id=$1
           AND relation='control_audit_log_checkpoints' AND facts->>'checkpoint_seq'='2'",
    )
    .bind(&f.id)
    .fetch_one(&mut *invalid)
    .await?;
    sqlx::query(
        "UPDATE public.publication_guards SET facts=facts||jsonb_build_object('checkpoint_id',NULL)
        WHERE store_id=$1 AND relation='control_audit_log' AND facts->>'audit_order'='4'",
    )
    .bind(&f.id)
    .execute(&mut *invalid)
    .await?;
    invalid.commit().await?;
    assert_eq!(
        audit::verify_latest_checkpoint(&f.pool).await,
        AuditIntegrityState::TamperSuspected
    );
    sqlx::query("UPDATE public.publication_guards SET facts=facts||jsonb_build_object('checkpoint_id',$2::text)
        WHERE store_id=$1 AND relation='control_audit_log' AND facts->>'audit_order'='4'")
        .bind(&f.id).bind(stamp).execute(&f.pg).await?;
    assert_eq!(
        audit::verify_latest_checkpoint(&f.pool).await,
        AuditIntegrityState::Verified
    );
    sqlx::query("UPDATE public.publication_guards SET facts=jsonb_set(facts,'{payload}',to_jsonb('changed'::text))
        WHERE store_id=$1 AND relation='control_audit_log' AND facts->>'event_type'='audit_budget_half_open_probe'")
        .bind(&f.id).execute(&f.pg).await?;
    assert_eq!(
        audit::verify_latest_checkpoint(&f.pool).await,
        AuditIntegrityState::TamperSuspected
    );
    let owner = crate::review_storage::recovery::cold::Owner::new(
        &f.id,
        &sqlx::query_scalar::<_, String>(
            "SELECT import_sha256 FROM public.session_stores WHERE store_id=$1",
        )
        .bind(&f.id)
        .fetch_one(&f.pg)
        .await?,
    )?;
    assert!(
        session_store::Execution::open(f.pg.clone(), &owner, &std::env::temp_dir())
            .await
            .is_err()
    );
    f.finish().await
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn policy_revocation_orders_release_and_recovery_without_local_connections() -> Result<()> {
    use crate::repos::review_source_access::{configure, PolicyRule, Recipient};
    let mut f = Fixture::new().await?;
    f.command().await?;
    let run: domain::ids::RunId = "51edc008-4770-4043-8852-3d30a9e33e21".parse()?;
    let rule = PolicyRule {
        recipient: Recipient::Principal {
            run_id: run,
            principal_id: "reviewer".into(),
        },
        source_name: "proposal_review_a".into(),
        allowed: true,
    };
    let grant = [rule.clone()];
    let deny = [PolicyRule {
        allowed: false,
        ..rule
    }];
    let mut held = Vec::new();
    for _ in 0..f.pool.options().get_max_connections() {
        held.push(f.pool.acquire().await?);
    }
    let before = get(&f.pool).unwrap().execution_confirmed();
    tokio::time::timeout(std::time::Duration::from_secs(4),async{
        assert_eq!(configure(&f.pool,run,0,&grant).await?,1);
        let release=crate::session_store::authority::native::publication_read(&f.pool).await.unwrap();
        let mut revoke=Box::pin(configure(&f.pool,run,1,&deny));
        assert!(tokio::time::timeout(std::time::Duration::from_millis(100),&mut revoke).await.is_err());
        assert_eq!(get(&f.pool).unwrap().execution_confirmed(),before+2);
        drop(release);
        assert_eq!(revoke.await?,2);
        assert_eq!(configure(&f.pool,run,1,&deny).await?,2,"same original request");
        assert!(configure(&f.pool,run,1,&grant).await.is_err());
        assert_eq!(get(&f.pool).unwrap().execution_confirmed(),before+4);
        let one:(i64,i64)=sqlx::query_as("SELECT count(*),COUNT(DISTINCT stamp) FROM (
             SELECT xmin::text AS stamp FROM public.publication_guards WHERE store_id=$1
               AND relation IN ('control_review_source_access_policies','review_source_access_policies')
               AND identity=$2 AND facts->>'version'='2' AND facts->>'rules_json'=$3
             UNION ALL SELECT xmin::text FROM public.execution_frontiers WHERE store_id=$1 AND applied_seq=$4
             ) cut")
            .bind(&f.id).bind(run.to_string()).bind(serde_json::to_string(&deny)?)
            .bind(before+4).fetch_one(&f.pg).await?;
        assert_eq!(one,(3,1));
        sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
            VALUES($1,'control_review_unconfined_provider_owners','foreign',jsonb_build_object('owner','foreign'))")
            .bind(&f.id).execute(&f.pg).await?;
        assert!(configure(&f.pool,run,2,&grant).await.is_err(),"foreign exposure");
        sqlx::query("DELETE FROM public.publication_guards WHERE store_id=$1
           AND relation='control_review_unconfined_provider_owners' AND identity='foreign'")
            .bind(&f.id).execute(&f.pg).await?;
        anyhow::Ok(())
    }).await??;
    drop(held);
    f.close().await;
    f.pool = connect(&f.url, &f.pg).await?;
    let local: (i64, String) = sqlx::query_as(
        "SELECT version,rules_json FROM review_source_access_policies WHERE run_id=$1",
    )
    .bind(run.to_string())
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(local, (2, serde_json::to_string(&deny)?));
    assert_eq!(configure(&f.pool, run, 1, &deny).await?, 2);
    f.finish().await
}
