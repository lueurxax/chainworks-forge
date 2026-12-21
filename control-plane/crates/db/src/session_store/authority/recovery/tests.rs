use super::*;
use crate::{
    evidence_spool::sha256_hex,
    session_store::{self, backup},
    writer,
};
use backup::fixture::{capture, restore, verify};
use sqlx::PgPool;
use std::sync::Arc;
struct Fixture {
    _root: tempfile::TempDir,
    db: PgPool,
    pg: PgPool,
    url: String,
    store: String,
}

async fn repository(url: &str) -> Result<PgPool> {
    crate::pg_fixture::registered(url).await
}

impl Fixture {
    async fn new() -> Result<Self> {
        let pg = crate::pg_fixture::server().await?;
        let root = tempfile::tempdir()?;
        let url = root.path().join("fresh").display().to_string();
        let db = repository(&url).await?;
        let store = session_store::get(&db)
            .context("unbound repository")?
            .id
            .clone();
        crate::pg_fixture::require_owner(&db, pg.clone()).await?;
        Ok(Self {
            _root: root,
            db,
            pg,
            url,
            store,
        })
    }
    async fn stage(&self) -> Result<()> {
        let mut tx = writer::begin_repository_transaction(&self.db, "work_items.enqueue").await?;
        sqlx::query("INSERT INTO work_items(id,kind,status,payload_json,created_at,scheduled_at,attempt_count)
                VALUES('queued','advance_run','pending','{}','2026-01-01','2026-01-01',0)")
            .execute(&mut **tx).await?;
        let bytes = vec![0u8, 255, 37];
        sqlx::query(
            "INSERT INTO workflow_output_objects(sha256,size_bytes,inline_body) VALUES($1,3,$2)",
        )
        .bind(sha256_hex(&bytes))
        .bind(bytes)
        .execute(&mut **tx)
        .await?;
        tx.commit().await
    }
    async fn stop(&self) {
        if let Some(writer) = writer::shared_writer_for(&self.db).await {
            writer.shutdown().await;
        }
        self.db.close().await;
    }
    async fn remove_namespace(&self) -> Result<()> {
        sqlx::query("DELETE FROM public.run_progress WHERE store_id=$1")
            .bind(&self.store)
            .execute(&self.pg)
            .await?;
        sqlx::query("DELETE FROM public.session_stores WHERE store_id=$1")
            .bind(&self.store)
            .execute(&self.pg)
            .await?;
        Ok(())
    }
    async fn check(&self) -> Result<()> {
        let row: (i64, String, String) = sqlx::query_as(
            "SELECT f.applied_seq,w.status,o.inline_body
            FROM public.execution_frontiers f JOIN public.work_items w USING(store_id)
            JOIN public.workflow_output_objects o USING(store_id) WHERE f.store_id=$1",
        )
        .bind(&self.store)
        .fetch_one(&self.pg)
        .await?;
        let expected = session_store::get(&self.db)
            .context("absent")?
            .execution_confirmed();
        assert_eq!(row, (expected, "pending".into(), "00ff25".into()));
        Ok(())
    }

    async fn capture_principal_history(&self) -> Result<Vec<u8>> {
        use crate::repos::review_source_access::SourceProvenance;
        use domain::{
            ids::{IdeaId, RunId},
            review_context::SourceReference,
        };

        let run_id = RunId::new();
        let sources = [
            SourceProvenance::IdeaSeed {
                run_id,
                idea_id: IdeaId::new(),
            },
            SourceProvenance::WorkflowOutput {
                source: SourceReference {
                    run_id,
                    name: "decision".into(),
                    producing_generation: 3,
                    source_sha256: sha256_hex(b"accepted"),
                },
            },
            SourceProvenance::FileGeneration {
                run_id,
                name: "generated".into(),
                generation_id: uuid::Uuid::new_v4().to_string(),
                source_sha256: sha256_hex(b"content"),
            },
            SourceProvenance::LegacyArtifact {
                run_id,
                name: "imported".into(),
                artifact_id: uuid::Uuid::new_v4().to_string(),
                source_sha256: None,
            },
        ];
        sqlx::query(
            "INSERT INTO public.principal_release_admissions
             (store_id,admission_id,run_id,principal_id,policy_version,sources_json,admitted_at)
             VALUES ($1,$2,$3,'reader',4,$4,'2026-01-01T10:00:00+00:00'),
                    ($1,$5,$3,'reader',5,'[]','2026-01-01T10:01:00+00:00')",
        )
        .bind(&self.store)
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(run_id.to_string())
        .bind(serde_json::to_string(&sources)?)
        .bind(uuid::Uuid::new_v4().to_string())
        .execute(&self.pg)
        .await?;
        session_store::flush_execution(&self.db).await?;
        capture(&self.pg, &self.store).await
    }
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn principal_history_survives_cold_restore_and_restart_without_agent_grants() -> Result<()> {
    let mut f = Fixture::new().await?;
    let other = Fixture::new().await?;
    other.capture_principal_history().await?;
    let bytes = f.capture_principal_history().await?;
    let exported: Value = serde_json::from_slice(&bytes)?;
    let rows = exported["tables"][PRINCIPAL_ADMISSIONS].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|r| r["store_id"] == f.store && r["principal_id"] == "reader"));
    assert!(rows
        .iter()
        .any(|r| r["policy_version"] == 5 && r["sources_json"] == "[]"));
    let snapshot = verify(&f.pg, &f.store, &bytes, &sha256_hex(&bytes)).await?;
    f.stop().await;
    f.remove_namespace().await?;
    restore(&f.pg, &snapshot).await?;
    restore(&f.pg, &snapshot).await?;
    f.db = repository(&f.url).await?;
    let (restored, missing) = read(&mut *f.pg.acquire().await?, &f.store).await?;
    assert!(missing.is_empty());
    assert_eq!(&restored[PRINCIPAL_ADMISSIONS], rows);
    let local_admissions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM review_source_release_admissions")
            .fetch_one(&f.db)
            .await?;
    assert_eq!(local_admissions, 0);
    assert!(!restored["publication_guards"]
        .iter()
        .any(|row| row["relation"] == "control_review_source_release_admissions"));
    sqlx::query(
        "UPDATE public.principal_release_admissions SET principal_id='other' WHERE store_id=$1",
    )
    .bind(&f.store)
    .execute(&f.pg)
    .await?;
    f.stop().await;
    let error = restore(&f.pg, &snapshot).await.unwrap_err();
    assert_eq!(error.to_string(), "session_restore_rows_mismatch");
    other.stop().await;
    f.remove_namespace().await?;
    other.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn principal_history_rejects_rehashed_foreign_store_and_invalid_sources() -> Result<()> {
    use crate::repos::review_source_access::SourceProvenance;
    use domain::ids::{IdeaId, RunId};

    let mut f = Fixture::new().await?;
    let bytes = f.capture_principal_history().await?;
    let original: Value = serde_json::from_slice(&bytes)?;
    let foreign = uuid::Uuid::new_v4().to_string();
    let run_id: RunId =
        serde_json::from_value(original["tables"][PRINCIPAL_ADMISSIONS][0]["run_id"].clone())?;
    let other_run = serde_json::to_string(&[SourceProvenance::IdeaSeed {
        run_id: RunId::new(),
        idea_id: IdeaId::new(),
    }])?;
    let invalid = serde_json::to_string(&[SourceProvenance::FileGeneration {
        run_id,
        name: "private".into(),
        generation_id: "1".into(),
        source_sha256: "invalid".into(),
    }])?;
    let no_id = serde_json::to_string(&[SourceProvenance::LegacyArtifact {
        run_id,
        name: "imported".into(),
        artifact_id: String::new(),
        source_sha256: None,
    }])?;
    for (field, value, reason) in [
        ("store_id", foreign, "principal_history_identity"),
        (
            "principal_id",
            String::new(),
            "principal_history_principal_missing",
        ),
        ("sources_json", other_run, "principal_history_provenance"),
        (
            "sources_json",
            invalid.clone(),
            "principal_history_provenance",
        ),
        ("sources_json", no_id, "principal_history_provenance"),
        (
            "agent_execution_id",
            uuid::Uuid::new_v4().to_string(),
            "principal_history_shape",
        ),
    ] {
        let mut altered = original.clone();
        altered["tables"][PRINCIPAL_ADMISSIONS][0][field] = Value::String(value);
        let encoded = serde_json::to_vec(&altered)?;
        let error = verify(&f.pg, &f.store, &encoded, &sha256_hex(&encoded))
            .await
            .err()
            .context("corrupt_principal_history_accepted")?;
        assert_eq!(error.to_string(), reason);
    }
    f.stop().await;
    sqlx::query("UPDATE public.principal_release_admissions SET sources_json=$1 WHERE store_id=$2")
        .bind(invalid)
        .bind(&f.store)
        .execute(&f.pg)
        .await?;
    let error = repository(&f.url).await.unwrap_err();
    assert!(error
        .chain()
        .any(|cause| cause.to_string() == "principal_history_provenance"));
    f.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn execution_owner_cannot_be_replaced_during_uncommitted_work() -> Result<()> {
    let f = Fixture::new().await?;
    f.stage().await?;
    let mut tx = writer::begin_repository_transaction(&f.db, "work_items.claim_next").await?;
    sqlx::query("UPDATE work_items SET status='running',attempt_count=1 WHERE id='queued'")
        .execute(&mut **tx)
        .await?;
    let owner = f.store.parse()?;
    let contender = sqlx::postgres::PgPoolOptions::new()
        .connect_with((*f.pg.connect_options()).clone().options([("chainworks.store_id",f.store.clone())])).await?;
    assert!(session_store::lease::Lease::claim(&contender, owner)
        .await?
        .is_none());
    let capture = capture(&f.pg, &f.store);
    tokio::pin!(capture);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut capture)
            .await
            .is_err()
    );
    tx.rollback().await?;
    let bytes = capture.await?;
    verify(&f.pg, &f.store, &bytes, &sha256_hex(&bytes)).await?;
    f.check().await?;
    f.stop().await;
    f.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn operator_restore_verifies_owner_after_controller_restart() -> Result<()> {
    use crate::repos::execution_source_scopes::{ProcessIdentity, ScopeController};
    use crate::review_storage::{self, lifecycle, recovery};
    let mut f = Fixture::new().await?;
    let identity = ProcessIdentity {
        pid: std::process::id(),
        uid: 501,
        parent_pid: 1,
        process_group_id: std::process::id(),
        start_seconds: 1_798_000_000,
        start_micros: 1,
        executable: std::env::current_exe()?,
    };
    ScopeController::start(&f.db, identity.clone()).await?;
    let path = crate::pg_fixture::backup_destination(&f.db).await?;
    let window = recovery::begin_backup(&f.db, &path).await?;
    recovery::complete_backup(&f.db, &window).await?;
    // The host can report a path change between the sealed cut and a crash.
    let now = chrono::Utc::now();
    let observation = crate::repos::scheduler::HostInterruptionEpoch {
        id: uuid::Uuid::new_v4().to_string(),
        kind: "network_migration".to_owned(),
        started_at: now,
        ended_at: Some(now),
        monotonic_gap_ms: None,
        wall_clock_gap_ms: None,
        details_json: Some(r#"{"source":"network_path_change"}"#.into()),
        created_at: now,
    };
    writer::shared_writer_for(&f.db)
        .await
        .unwrap()
        .record_network_migration(&observation, &Default::default())
        .await?
        .unwrap();
    session_store::flush_execution(&f.db).await?;
    let observed: backup::Snapshot = serde_json::from_slice(&capture(&f.pg, &f.store).await?)?;
    backup::verify_temporary(&f.pg, &observed).await?;
    let history = &observed.tables;
    let report = history[SCHEDULER_REPORTS].last().unwrap();
    let facts = &history["publication_guards"]
        .iter()
        .find(|g| g["identity"] == observation.id)
        .unwrap()["facts"];
    super::observations::validate(report, facts)?;
    let mut changed_report = report.clone();
    changed_report["wait_ms"] = serde_json::json!(report["wait_ms"].as_i64().unwrap() + 1);
    assert!(super::observations::validate(&changed_report, facts).is_err());
    let mut changed_epoch = facts.clone();
    changed_epoch["details_json"] = serde_json::Value::Null;
    assert!(super::observations::validate(report, &changed_epoch).is_err());
    drop(observed);
    let epoch = "SELECT epoch FROM public.execution_source_epochs WHERE store_id=current_setting('chainworks.store_id')";
    let old: String = sqlx::query_scalar(epoch).fetch_one(&f.db).await?;
    f.stop().await;
    f.db = repository(&f.url).await?;
    ScopeController::start(&f.db, identity).await?;
    session_store::flush_execution(&f.db).await?;
    let current: String = sqlx::query_scalar(epoch).fetch_one(&f.db).await?;
    assert_ne!(old, current, "restart did not rotate the controller");
    // Run the same maintenance writer that records a restarted daemon.
    crate::repos::maintenance::run_reaper(&f.db).await?;
    // The operator starts a new process after sealing the backup. P083
    // requires an additional baseline before the process can serve requests.
    let boot = "clock-restart-test";
    let (sample, generation) =
        session_store::clock::startup(&f.db, boot, 910, chrono::Utc::now()).await?;
    assert_eq!(generation, 1);
    assert_eq!(session_store::clock::current(&f.db).await?, Some(sample));
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.execution_clock_baselines WHERE store_id=$1",
    )
    .bind(&f.store)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(count, 1);
    let barrier =
        review_storage::restore_pause::on(format!("operator-restore:{}", window.backup_id));
    let local = f.db.clone();
    let mut restoring = tokio::spawn(async move {
        lifecycle::restore_last_verified_expected(&local, &window.backup_id).await
    });
    tokio::select! {
        result = &mut restoring => {
            result??;
            anyhow::bail!("restore skipped the second comparison")
        }
        reached = tokio::time::timeout(std::time::Duration::from_secs(8),barrier.entered()) => reached?,
    }
    let now = chrono::Utc::now();
    let event = crate::repos::scheduler::HostInterruptionEpoch {
        id: uuid::Uuid::new_v4().to_string(),
        kind: "network_migration".to_owned(),
        started_at: now,
        ended_at: Some(now),
        monotonic_gap_ms: None,
        wall_clock_gap_ms: None,
        details_json: Some(r#"{"source":"network_path_change"}"#.into()),
        created_at: now,
    };
    let mut write = Box::pin(crate::repos::scheduler::insert_host_interruption_epoch(
        &f.db, &event,
    ));
    let early = tokio::time::timeout(std::time::Duration::from_millis(300), &mut write).await;
    barrier.release();
    let missing = restoring.await??;
    assert!(missing.is_empty(), "operator restore reported a gap");
    assert!(
        early.is_err(),
        "non-disruptive monitor crossed the restore fence"
    );
    write.await?;
    session_store::flush_execution(&f.db).await?;
    let recorded: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.publication_guards WHERE store_id=$1
            AND relation='control_host_interruption_epochs' AND identity=$2",
    )
    .bind(&f.store)
    .bind(&event.id)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(recorded, 1, "monitor must be retained after restoration");
    let survives: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.scheduler_reports s JOIN public.publication_guards g ON g.store_id=s.store_id
           AND g.identity=s.snapshot->>'last_host_interruption_epoch_id' AND g.relation='control_host_interruption_epochs'
         WHERE s.store_id=$1 AND g.identity=$2 AND s.operation='host_interruption.record_non_disruptive_epoch'")
        .bind(&f.store).bind(&observation.id).fetch_one(&f.pg).await?;
    assert_eq!(
        survives, 1,
        "post-cut monitor record disappeared or was replayed"
    );
    let retained: String = sqlx::query_scalar(
        "SELECT facts->>'epoch' FROM public.publication_guards
         WHERE store_id=$1 AND relation='execution_source_controller'",
    )
    .bind(&f.store)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(current, retained, "restore replaced the controller");
    let record: (i64, String, String) = sqlx::query_as(
        "SELECT rotation,prior_epoch,epoch FROM public.execution_source_epochs WHERE store_id=$1",
    )
    .bind(&f.store)
    .fetch_one(&f.pg)
    .await?;
    assert_eq!(record, (2, old, current));
    sqlx::query("UPDATE public.execution_source_epochs SET epoch=$2 WHERE store_id=$1")
        .bind(&f.store)
        .bind(uuid::Uuid::new_v4().to_string())
        .execute(&f.pg)
        .await?;
    let err = super::read(&mut *f.pg.acquire().await?, &f.store)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "source_epoch_mismatch");
    sqlx::query("DELETE FROM public.execution_source_epochs WHERE store_id=$1")
        .bind(&f.store)
        .execute(&f.pg)
        .await?;
    let missing = super::read(&mut *f.pg.acquire().await?, &f.store)
        .await
        .unwrap_err();
    assert_eq!(missing.to_string(), "source_epoch_mismatch");
    f.stop().await;
    f.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_cold_restore_includes_queue_and_publication_and_rejects_divergence() -> Result<()>
{
    let mut f = Fixture::new().await?;
    crate::repos::steward::set_post_run_trigger_config(&f.db, true, 7).await?;
    f.stage().await?;
    f.check().await?;
    session_store::flush_execution(&f.db).await?;
    let bytes = capture(&f.pg, &f.store).await?;
    let snapshot = verify(&f.pg, &f.store, &bytes, &sha256_hex(&bytes)).await?;
    f.stop().await;
    f.remove_namespace().await?;
    restore(&f.pg, &snapshot).await?;
    restore(&f.pg, &snapshot).await?;
    f.db = repository(&f.url).await?;
    f.check().await?;
    let trigger = crate::repos::steward::post_run_trigger_config(&f.db).await?;
    assert_eq!(trigger, (true, 7));
    f.stop().await;
    sqlx::query("UPDATE public.work_items SET attempt_count=1 WHERE store_id=$1")
        .bind(&f.store)
        .execute(&f.pg)
        .await?;
    assert!(restore(&f.pg, &snapshot).await.is_err());
    f.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn startup_receipts_wait_for_commit_confirmation_but_refuse_a_lost_reply() -> Result<()> {
    let f = Fixture::new().await?;
    let store = session_store::get(&f.db).unwrap();
    // Model a normalization writer awaiting PostgreSQL's commit reply while
    // startup reconciles the terminal preclaims of interrupted providers.
    for confirmed in [true, false] {
        let writer = store.authority.write().await;
        store.authority.set_uncertain(true);
        let mut read = std::pin::pin!(session_store::completion::unsettled_times(&f.db));
        assert!(futures_util::poll!(&mut read).is_pending(), "must join the in-flight writer");
        let mut health = std::pin::pin!(crate::repos::storage_health::latest_write_pressure_snapshot(&f.db));
        assert!(futures_util::poll!(&mut health).is_pending(), "health must join the in-flight writer");
        if confirmed {
            store.authority.set_uncertain(false);
        }
        drop(writer);
        let outcome = read.await;
        if confirmed {
            assert!(outcome?.unwrap().is_empty());
            assert!(health.await?.is_none());
        } else {
            assert_eq!(outcome.unwrap_err().to_string(), "publication_outcome_unknown");
            assert_eq!(health.await.err().unwrap().to_string(), "publication_outcome_unknown");
        }
    }
    f.stop().await;
    f.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn archive_waits_for_commit_confirmation_but_refuses_a_lost_reply() -> Result<()> {
    let f = Fixture::new().await?;
    let store = session_store::get(&f.db).unwrap();
    // Exercise both sides of the same fence without racing a sleep.
    for confirmed in [true, false] {
        let writer = store.authority.write().await;
        store.authority.set_uncertain(true);
        let mut tick = std::pin::pin!(crate::review_storage::lifecycle::step(&f.db));
        assert!(futures_util::poll!(&mut tick).is_pending());
        if confirmed {
            store.authority.set_uncertain(false);
        }
        drop(writer);
        let outcome = tick.await;
        if confirmed {
            outcome?;
        } else {
            assert_eq!(outcome.err().unwrap().to_string(), "publication_outcome_unknown");
        }
    }
    f.stop().await;
    f.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn ambiguous_commit_replays_once_and_wrong_branch_is_rejected() -> Result<()> {
    let mut f = Fixture::new().await?;
    f.stage().await?;
    let bytes = capture(&f.pg, &f.store).await?;
    let snapshot = verify(&f.pg, &f.store, &bytes, &sha256_hex(&bytes)).await?;
    // Lose the process's confirmation immediately after the durable commit.
    let store = session_store::get(&f.db).unwrap();
    store.authority.set_uncertain(true);
    assert!(super::super::native::require_confirmed(&store).is_err());
    f.stop().await;
    f.db = repository(&f.url).await?;
    f.check().await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM work_items WHERE id='queued'")
        .fetch_one(&f.db)
        .await?;
    assert_eq!(count, 1);
    f.stop().await;
    sqlx::query("UPDATE public.execution_frontiers SET token=repeat('a',32) WHERE store_id=$1")
        .bind(&f.store)
        .execute(&f.pg)
        .await?;
    assert!(restore(&f.pg, &snapshot).await.is_err());
    f.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn lost_attempt_rejects_entire_mixed_publication_and_queue_transaction() -> Result<()> {
    let f = Fixture::new().await?;
    f.stage().await?;
    sqlx::query("UPDATE public.work_items SET attempt_count=1 WHERE store_id=$1")
        .bind(&f.store)
        .execute(&f.pg)
        .await?;
    let mut tx = writer::begin_repository_transaction(&f.db, "work_items.claim_next").await?;
    sqlx::query("UPDATE workflow_output_objects SET inline_body=NULL")
        .execute(&mut **tx)
        .await?;
    let cas=sqlx::query("UPDATE work_items SET status='running',attempt_count=1 WHERE id='queued' AND status='pending' AND attempt_count=0")
        .execute(&mut **tx).await?;
    assert_eq!(cas.rows_affected(), 0);
    tx.rollback().await?;
    f.check().await?;
    f.stop().await;
    f.remove_namespace().await
}
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn queue_json_update_preserves_the_original_db_text_and_next_cas() -> Result<()> {
    let f = Fixture::new().await?;
    f.stage().await?;
    for index in 1..=2 {
        let mut tx = writer::begin_repository_transaction(&f.db, "work_items.claim_next").await?;
        sqlx::query(
            "UPDATE work_items SET payload_json=jsonb_set(payload_json::jsonb,'{claim}',
             jsonb_build_object('source','Привет / 𝄞','n',$1::int,'absent',NULL))::text WHERE id='queued'",
        )
        .bind(index)
        .execute(&mut **tx)
        .await?;
        tx.commit().await?;
        let local: String =
            sqlx::query_scalar("SELECT payload_json FROM work_items WHERE id='queued'")
                .fetch_one(&f.db)
                .await?;
        let remote: String = sqlx::query_scalar(
            "SELECT payload_json FROM public.work_items WHERE store_id=$1 AND id='queued'",
        )
        .bind(&f.store)
        .fetch_one(&f.pg)
        .await?;
        assert_eq!(local.as_bytes(), remote.as_bytes());
    }
    f.stop().await;
    f.remove_namespace().await
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn scheduler_history_rejects_rehashed_corruption_and_survives_cold_restore() -> Result<()> {
    use crate::repos::scheduler::{
        commit_invoke_start, get_service_state, latest_health_snapshot, refresh_queue_summaries,
        SchedulerServiceState,
    };
    use domain::provider::InvokeAgentCapacityConfig;
    use serde_json::json;

    let mut f = Fixture::new().await?;
    let run = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let mut tx = writer::begin_repository_transaction(&f.db, "work_items.enqueue").await?;
    sqlx::query(
        "INSERT INTO work_items(id,kind,status,payload_json,run_id,created_at,scheduled_at,started_at,attempt_count)
         VALUES('claimed','invoke_agent','running',$1,$2,$3,$3,$3,1),
               ('next','invoke_agent','pending',$1,$2,$3,$3,NULL,0)",
    )
    .bind(json!({"provider":"codex","stage_execution_id":uuid::Uuid::new_v4().to_string()}).to_string())
    .bind(&run)
    .bind(now.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    crate::session_store::authority::bind_scheduler_claim(&mut **tx,&run,"claimed").await?;
    tx.commit().await?;
    session_store::flush_execution(&f.db).await?;

    let service = SchedulerServiceState {
        scope: "run".into(),
        scope_id: run.clone(),
        last_served_at: Some(now),
        last_claimed_work_item_id: Some("claimed".into()),
        updated_at: now,
    };
    let capacity = InvokeAgentCapacityConfig::default();
    commit_invoke_start(&f.db, &service, &capacity).await?;
    refresh_queue_summaries(&f.db, &capacity).await?;
    let health = latest_health_snapshot(&f.db)
        .await?
        .context("missing_health_snapshot")?;
    assert_eq!(
        (health.queued_count, health.active_agent_executions),
        (1, 1)
    );
    let bytes = capture(&f.pg, &f.store).await?;
    let exported: Value = serde_json::from_slice(&bytes)?;
    let history = exported["tables"][SCHEDULER_REPORTS]
        .as_array()
        .context("missing_history")?;
    assert_eq!(history.len(), 2);
    let first = history
        .iter()
        .position(|row| row["revision"] == 1)
        .context("missing_start")?;
    let second = 1 - first;
    assert_eq!(history[first]["service"], serde_json::to_value(&service)?);
    assert_eq!(history[second]["snapshot"], serde_json::to_value(&health)?);
    assert_eq!(history[second]["summaries"][1]["scope_id"], run);
    assert!(history[second]["service"].is_null());

    let mut invalid = f.pg.begin().await?;
    sqlx::query(
        "UPDATE public.scheduler_reports SET operation='work_items.complete', receipt_id='orphan'
         WHERE store_id=$1 AND revision=2",
    )
    .bind(&f.store)
    .execute(&mut *invalid)
    .await?;
    let error = read(&mut invalid, &f.store).await.unwrap_err();
    assert_eq!(error.to_string(), "scheduler_receipt_missing");
    invalid.rollback().await?;

    f.stop().await;
    f.remove_namespace().await?;
    for (revision, pointer, replacement, expected) in [
        (
            first,
            "/store_id",
            json!("foreign"),
            "scheduler_restore_store_mismatch",
        ),
        (second, "/revision", json!(3), "scheduler_revision_gap"),
        (second, "/revision", json!(1), "scheduler_revision_gap"),
        (
            first,
            "/service/scope_id",
            json!("foreign"),
            "scheduler_service_scope",
        ),
        (
            first,
            "/service/last_claimed_work_item_id",
            json!("unknown"),
            "scheduler_service_work_missing",
        ),
        (
            first,
            "/service",
            Value::Null,
            "scheduler_service_operation",
        ),
        (
            second,
            "/snapshot/id",
            history[first]["snapshot"]["id"].clone(),
            "scheduler_snapshot_identity",
        ),
        (
            second,
            "/snapshot/db_writer_wait_p95_ms",
            json!(-1),
            "scheduler_history_mismatch",
        ),
        (
            second,
            "/snapshot/active_agent_executions",
            json!("1"),
            "scheduler_report_shape",
        ),
        (
            second,
            "/snapshot/command_latency_p95_ms_json",
            json!(r#"{"cancel_run":-7}"#),
            "scheduler_command_latency",
        ),
        (
            second,
            "/summaries/1/scope_id",
            json!("different"),
            "scheduler_summary_scope",
        ),
        (second, "/summaries", json!([]), "scheduler_summary_totals"),
        (
            second,
            "/operation",
            json!(""),
            "scheduler_report_operation",
        ),
        (
            second,
            "/receipt_id",
            json!("orphan"),
            "scheduler_receipt_missing",
        ),
    ] {
        let mut altered = exported.clone();
        let row = &mut altered["tables"][SCHEDULER_REPORTS][revision];
        if pointer == "/receipt_id" {
            row["operation"] = json!("work_items.complete");
        }
        *row.pointer_mut(pointer).context("missing_test_field")? = replacement;
        let encoded = serde_json::to_vec(&altered)?;
        let error = verify(&f.pg, &f.store, &encoded, &sha256_hex(&encoded))
            .await
            .err()
            .with_context(|| format!("tampered {pointer} accepted"))?;
        assert_eq!(
            error.to_string(),
            expected,
            "incorrect rejection of {pointer}"
        );
    }

    let snapshot = verify(&f.pg, &f.store, &bytes, &sha256_hex(&bytes)).await?;
    restore(&f.pg, &snapshot).await?;
    restore(&f.pg, &snapshot).await?;
    f.db = repository(&f.url).await?;
    let (restored, missing) = read(&mut *f.pg.acquire().await?, &f.store).await?;
    assert!(missing.is_empty());
    assert_eq!(&restored[SCHEDULER_REPORTS], history);
    assert_eq!(get_service_state(&f.db, "run", &run).await?, Some(service));
    assert_eq!(latest_health_snapshot(&f.db).await?, Some(health));
    f.stop().await;
    f.remove_namespace().await
}
