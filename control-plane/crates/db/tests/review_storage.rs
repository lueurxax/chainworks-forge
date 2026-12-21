//! Native route/candidate acceptance tests. PostgreSQL cases require the isolated
//! Every repository and its archive use a marked disposable PostgreSQL instance.
use anyhow::{Context, Result};
use db::repos::workflow_outputs::{self as outputs, CommitOutputs};
use domain::ids::{IdeaId, RunId, StageExecutionId};
use sqlx::PgPool;
use std::{collections::BTreeMap, sync::Arc};

#[path = "review_storage/grouped_publication.rs"]
mod grouped_publication;
#[path = "review_storage/prefetch_cost.rs"]
mod prefetch_cost;

async fn setup() -> Result<(PgPool, RunId, String)> {
    setup_at("").await
}
async fn setup_at(url: &str) -> Result<(PgPool, RunId, String)> {
    let pool = crate::pg_fixture::registered(url).await?;
    let run = RunId::new();
    let idea = IdeaId::new().to_string();
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'test','test','now')")
        .bind(&idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES ($1,$2,'running','wf','wf','unused','unused','now','review')").bind(run.to_string()).bind(idea).execute(&pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    Ok((pool, run, stage))
}

#[tokio::test]
async fn postgres_routes_are_durable_and_compare_epochs() -> Result<()> {
    let (pool, run, _) = setup().await?;
    let route = db::review_storage::route(&pool, run).await?;
    assert_eq!(
        (route.backend.as_str(), route.epoch, route.state.as_str()),
        ("postgresql_v1", 1, "active")
    );
    let frozen = crate::pg_fixture::race_epoch(&pool,run,1,"active","freezing").await?;
    assert_eq!(frozen.state, "freezing");
    assert!(crate::pg_fixture::race_epoch(&pool,run,0,"active","freezing")
        .await
        .is_err());
    assert_eq!(db::review_storage::route(&pool, run).await?.epoch, 2);
    Ok(())
}

#[tokio::test]
async fn scoped_binary_bodies_do_not_alias_other_scopes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let bytes = [0, 255, 1, 128, 42];
    let a =
        db::review_storage::bodies::put(root.path(), "scope-a", &bytes, "application/octet-stream")
            .await?;
    let b =
        db::review_storage::bodies::put(root.path(), "scope-b", &bytes, "application/octet-stream")
            .await?;
    assert_eq!(
        db::review_storage::bodies::read(root.path(), &a).await?,
        bytes
    );
    assert_eq!(a.sha256, b.sha256);
    tokio::fs::remove_file(db::review_storage::bodies::path(root.path(), &a)?).await?;
    assert_eq!(
        db::review_storage::bodies::read(root.path(), &b).await?,
        bytes
    );
    Ok(())
}

#[tokio::test]
async fn postgres_preparation_is_rejected_after_route_freeze_but_accepted_replay_survives(
) -> Result<()> {
    let (pool, run, stage) = setup().await?;
    let values = BTreeMap::from([("a".to_owned(), "first".to_owned())]);
    let req = CommitOutputs {
        run_id: run,
        stage_execution_id: &stage,
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "original",
        inputs: &[],
        outputs: &values,
    };
    let prepared = outputs::prepare(&pool, &req).await?;
    crate::pg_fixture::race_epoch(&pool,run,1,"active","freezing").await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "original",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert!(outputs::commit_prepared_tx(&mut tx, &prepared)
        .await
        .is_err());
    tx.rollback().await?;
    assert_eq!(outputs::current_generation(&pool, run).await?, 0);
    crate::pg_fixture::race_epoch(&pool,run,2,"freezing","active").await?;
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    crate::pg_fixture::race_epoch(&pool,run,3,"active","freezing").await?;
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    Ok(())
}

async fn postgres_setup() -> Result<(PgPool, RunId, String, sqlx::PgPool)> {
    let pg=crate::pg_fixture::server().await?;
    let (pool, run, stage) = setup().await?;
    db::review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, "postgresql_v1").await?;
    Ok((pool, run, stage, pg))
}

fn request<'a>(
    run: RunId,
    stage: &'a str,
    key: &'a str,
    base: i64,
    inputs: &'a [String],
    values: &'a BTreeMap<String, String>,
) -> CommitOutputs<'a> {
    CommitOutputs {
        run_id: run,
        stage_execution_id: stage,
        agent_execution_id: None,
        expected_generation: base,
        idempotency_key: key,
        inputs,
        outputs: values,
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_native_siblings_conflicts_and_offline_original_receipt() -> Result<()> {
    let (pool, run, stage, pg) = postgres_setup().await?;
    let a = BTreeMap::from([("proposal_review_a".into(), "Первое замечание".into())]);
    let b = BTreeMap::from([("proposal_review_b".into(), "independent sibling".into())]);
    let req_a = request(run, &stage, "proposal_review_a", 0, &[], &a);
    let req_b = request(run, &stage, "proposal_review_b", 0, &[], &b);
    let pa = outputs::prepare(&pool, &req_a).await?;
    let pb = outputs::prepare(&pool, &req_b).await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "proposal_review_a",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert_eq!(outputs::commit_prepared_tx(&mut tx, &pa).await?, 1);
    tx.commit().await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "proposal_review_b",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert_eq!(outputs::commit_prepared_tx(&mut tx, &pb).await?, 2);
    tx.commit().await?;
    let snapshot = outputs::read_at(&pool, run, "proposal_review_a", 2)
        .await?
        .unwrap();
    assert_eq!(
        (snapshot.generation, snapshot.content.as_str()),
        (1, "Первое замечание")
    );
    let conflict = BTreeMap::from([("proposal_review_a".into(), "changed".into())]);
    assert!(
        outputs::commit(&pool, &request(run, &stage, "overlap", 0, &[], &conflict))
            .await
            .is_err()
    );
    let changed_inputs = vec!["proposal_review_a".to_owned()];
    let c = BTreeMap::from([("proposal_review_c".into(), "stale".into())]);
    assert!(outputs::commit(
        &pool,
        &request(run, &stage, "stale", 0, &changed_inputs, &c)
    )
    .await
    .is_err());
    let body_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_output_objects WHERE inline_body IS NOT NULL",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        body_count, 0,
        "remote text must not be inserted into SQLite's writer payload"
    );
    pg.close().await;
    assert_eq!(
        outputs::commit(&pool, &req_a).await?,
        1,
        "durable original receipt precedes remote access"
    );
    assert!(matches!(
        outputs::commit(
            &pool,
            &request(run, &stage, "proposal_review_a", 0, &[], &conflict)
        )
        .await
        .unwrap_err()
        .downcast_ref(),
        Some(outputs::OutputError::IdempotencyConflict)
    ));
    assert!(matches!(
        outputs::read_at(&pool, run, "proposal_review_a", 2)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(db::review_storage::StorageError::Unavailable)
    ));
    let mut conn = pool.acquire().await?;
    assert_eq!(
        outputs::read_at_conn(&mut conn, run, "proposal_review_a", 2)
            .await?
            .unwrap()
            .content,
        "Первое замечание",
        "P113 transaction validation uses immutable verified local bytes"
    );
    let accepted: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&mut *conn)
            .await?;
    assert_eq!(accepted, 2);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn review_storage_write_cost_fresh_publication_uses_its_reserved_lease() -> Result<()> {
    let (pool, run, stage, _pg) = postgres_setup().await?;
    // Count lease rewrites without changing their result or interleaving another writer.
    let leases=crate::pg_fixture::WriteProbe::install(&pool,"publication_candidates","UPDATE",
         "OLD.lease_until_ms IS DISTINCT FROM NEW.lease_until_ms",
         "INSERT INTO @log@(entry) VALUES(NEW.candidate_id)").await?;
    let values = BTreeMap::from([("proposal_review_a".to_owned(), "fresh review".to_owned())]);
    let req = request(run, &stage, "fresh-lease", 0, &[], &values);
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    let redundant=leases.entries().await?.len();
    leases.remove().await?;
    assert_eq!(redundant, 0, "a fresh reservation already covers the PostgreSQL deadline");
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn review_storage_write_cost_remote_prepare_survives_local_spool_failure() -> Result<()> {
    let (pool, run, stage, pg) = postgres_setup().await?;
    let root = db::review_storage::bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    tokio::fs::create_dir_all(&root).await?;
    let scope = format!("workflow-output:{run}/proposal_review_a");
    let directory = root.join(db::evidence_spool::sha256_hex(scope.as_bytes()));
    tokio::fs::write(&directory, b"simulated unavailable spool directory").await?;
    let values = BTreeMap::from([("proposal_review_a".to_owned(), "recover me".to_owned())]);
    let req = request(run, &stage, "private-remote-only", 0, &[], &values);
    let fault = crate::pg_fixture::WriteProbe::install(
        &pool, "publication_candidates", "UPDATE",
        "OLD.state='reserved' AND NEW.state='prepared'",
        "RAISE EXCEPTION 'injected preparation failure'",
    ).await?;
    assert!(outputs::commit(&pool, &req).await.is_err());
    assert_eq!(outputs::current_generation(&pool, run).await?, 0);
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.publication_candidates WHERE run_id=$1 AND state='reserved'")
        .bind(run.to_string()).fetch_one(&pg).await?;
    assert_eq!(count, 1, "the durable reservation must remain private after preparation fails");
    fault.remove().await?;
    // The historical comparison tests both stores. Here the legacy
    // spool stays inaccessible through the retry and exact replay.
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    assert_eq!(tokio::fs::read(&directory).await?, b"simulated unavailable spool directory");
    assert_eq!(outputs::read_at(&pool, run, "proposal_review_a", 1)
        .await?.context("missing durable review")?.content, "recover me");
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_lease_expiry_route_epoch_and_rollback_preserve_head() -> Result<()> {
    let (pool, run, stage, _pg) = postgres_setup().await?;
    let values = BTreeMap::from([("proposal_review_a".into(), "candidate".into())]);
    let req = request(run, &stage, "expire", 0, &[], &values);
    let p = outputs::prepare(&pool, &req).await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE run_id=$1")
        .bind(run.to_string())
        .execute(&pool)
        .await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "expire",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert!(outputs::commit_prepared_tx(&mut tx, &p).await.is_err());
    tx.rollback().await?;
    assert_eq!(outputs::current_generation(&pool, run).await?, 0);
    let p = outputs::prepare(&pool, &req).await?;
    crate::pg_fixture::race_epoch(&pool,run,1,"active","freezing").await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "freeze",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert!(outputs::commit_prepared_tx(&mut tx, &p).await.is_err());
    tx.rollback().await?;
    assert!(outputs::read_at(&pool, run, "proposal_review_a", 0)
        .await?
        .is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_exact_reads_distinguish_corruption_and_missing_accepted_data() -> Result<()> {
    let (pool, run, stage, pg) = postgres_setup().await?;
    let values = BTreeMap::from([("proposal_review_a".into(), "immutable original".into())]);
    outputs::commit(
        &pool,
        &request(run, &stage, "proposal_review_a", 0, &[], &values),
    )
    .await?;
    let candidate: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    sqlx::query("UPDATE review_storage_outputs SET body=$1 WHERE candidate_id=$2 AND name='proposal_review_a'").bind(b"corrupt".as_slice()).bind(&candidate).execute(&pg).await?;
    assert!(matches!(
        outputs::read_at(&pool, run, "proposal_review_a", 1)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(db::review_storage::StorageError::Integrity)
    ));
    sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1")
        .bind(&candidate)
        .execute(&pg)
        .await?;
    assert!(matches!(
        outputs::read_at(&pool, run, "proposal_review_a", 1)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(db::review_storage::StorageError::Missing)
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_backup_barrier_rejects_reserved_writer_and_new_preparation() -> Result<()> {
    let (pool, run, stage, _pg) = postgres_setup().await?;
    let values = BTreeMap::from([("proposal_review_a".into(), "fenced body".into())]);
    let req = request(run, &stage, "before-backup", 0, &[], &values);
    let p = outputs::prepare(&pool, &req).await?;
    sqlx::query("INSERT INTO review_storage_backup_windows(backup_id,state,started_at_ms,deadline_ms,frontier,destination) VALUES('core-barrier','backup_freezing',0,1,0,'unused')").execute(&pool).await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "before-backup",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert!(
        outputs::commit_prepared_tx(&mut tx, &p).await.is_err(),
        "accepted frontier cannot advance during a coordinated backup"
    );
    tx.rollback().await?;
    assert!(outputs::prepare(
        &pool,
        &request(run, &stage, "during-backup", 0, &[], &values)
    )
    .await
    .is_err());
    assert_eq!(outputs::current_generation(&pool, run).await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_review_route_keeps_other_workflow_outputs_local_during_outage() -> Result<()> {
    let (pool, run, stage, pg) = postgres_setup().await?;
    pg.close().await;
    let values = BTreeMap::from([
        ("git_push_receipt".into(), "local receipt".into()),
        ("proposal_current".into(), "local proposal".into()),
    ]);
    let req = request(run, &stage, "local", 0, &[], &values);
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_current", 1)
            .await?
            .unwrap()
            .content,
        "local proposal"
    );
    let values = BTreeMap::from([("idea_brief".into(), "native recovery".into())]);
    let req = request(run, &stage, "local-tx", 1, &[], &values);
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "local-tx",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert_eq!(outputs::commit_tx(&mut tx, &req).await?, 2);
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_small_private_review_submission_uses_external_objects_and_remains_readable(
) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let url = format!("{}", directory.path().join("review.db").display());
    let (pool, run, stage) = setup_at(&url).await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(10)).await?;
    db::review_storage::verify_backend(&pg).await?;
    db::review_storage::install_backend(&pool, pg).await?;
    crate::pg_fixture::require_route(&pool, run, 1, "postgresql_v1").await?;
    let agent = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES($1,$2,$3,'fred','test','running','now')").bind(&agent).bind(&stage).bind(&stage).execute(&pool).await?;
    let payload = serde_json::json!({"task_name":"review","agent_id":"fred","stage_execution_id":stage,"task_inputs":[],"task_outputs":["proposal_review_fred"],"declared_outputs":[],"workflow_output_generation":0,"workflow_output_execution":agent,"workflow_data_plane":"forge_api_v1","p058_claimed":{"agent_execution_id":agent}});
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES($1,'invoke_agent',$2,'running',$3,'review','now','now')").bind(&agent).bind(payload.to_string()).bind(run.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES($1,$2,$2,$3,$3,'now','now')").bind(run.to_string()).bind(&stage).bind(&agent).execute(&pool).await?;
    let values = BTreeMap::from([(
        "proposal_review_fred".to_owned(),
        "short private review".to_owned(),
    )]);
    let req = CommitOutputs {
        run_id: run,
        stage_execution_id: &stage,
        agent_execution_id: Some(&agent),
        expected_generation: 0,
        idempotency_key: "private",
        inputs: &[],
        outputs: &values,
    };
    let received_before = chrono::Utc::now().timestamp_millis();
    outputs::submit(&pool, &req).await?;
    let received:i64=sqlx::query_scalar("SELECT received_at_ms FROM workflow_output_submissions WHERE run_id=$1 AND agent_execution_id=$2").bind(run.to_string()).bind(&agent).fetch_one(&pool).await?;
    assert!(received >= received_before && received <= chrono::Utc::now().timestamp_millis());
    outputs::submit(&pool, &req).await?;
    let replay_received:i64=sqlx::query_scalar("SELECT received_at_ms FROM workflow_output_submissions WHERE run_id=$1 AND agent_execution_id=$2").bind(run.to_string()).bind(&agent).fetch_one(&pool).await?;
    assert_eq!(
        received, replay_received,
        "replay preserves the original server arrival time"
    );
    let inline: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM workflow_output_objects WHERE inline_body IS NOT NULL",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        inline, 0,
        "short private review bytes must not enter the SQLite writer payload"
    );
    assert_eq!(
        outputs::read_submission(&pool, run, &stage, &agent)
            .await?
            .unwrap()
            .outputs,
        values
    );
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    assert_eq!(
        outputs::read_submission(&pool, run, &stage, &agent)
            .await?
            .unwrap()
            .outputs,
        values
    );
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_fred", 1)
            .await?
            .unwrap()
            .content,
        "short private review"
    );
    Ok(())
}

#[tokio::test]
async fn restored_database_does_not_inherit_the_live_backend_registration() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let live = directory.path().join("live.db");
    let (pool, _, _) = setup_at(&format!("{}", live.display())).await?;
    let path=directory.path().join("archive");
    let point=db::review_storage::recovery::cold::seal_owned(&pool,&path,None).await?;
    let backend=sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture@127.0.0.1:1/unreachable")?;
    db::review_storage::install_backend(&pool,backend).await?;
    crate::pg_fixture::with_recovered(&path,&point,async |restored| {
        let own=db::review_storage::backend_for(restored).await?.unwrap();
        assert_ne!(own.connect_options().get_port(),1);
        assert_eq!(db::session_store::connection::identity(&mut *restored.acquire().await?).await?,
            point.owner.to_string());
        assert_eq!(db::review_storage::backend_for(&pool).await?.unwrap().connect_options().get_port(),1);
        Ok(())
    }).await?;
    assert!(db::review_storage::is_fixture_backend(&pool).await?);
    assert!(!db::review_storage::backend_is_production_verified(&pool).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_concurrent_duplicate_deliveries_share_one_durable_acceptance() -> Result<()> {
    let (pool, run, stage, _pg) = postgres_setup().await?;
    for generation in 0..8 {
        let values = BTreeMap::from([(
            "proposal_review_a".to_owned(),
            format!("revision {generation}"),
        )]);
        let key = format!("concurrent-{generation}");
        let req = request(run, &stage, &key, generation, &[], &values);
        let (a, b, c) = tokio::join!(
            outputs::commit(&pool, &req),
            outputs::commit(&pool, &req),
            outputs::commit(&pool, &req)
        );
        assert_eq!(
            (a?, b?, c?),
            (generation + 1, generation + 1, generation + 1)
        );
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 8);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_original_receipt_survives_database_reopen_and_completed_execution() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let url = format!("{}", directory.path().join("restart.db").display());
    let (pool, run, stage) = setup_at(&url).await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(10)).await?;
    db::review_storage::verify_backend(&pg).await?;
    db::review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, "postgresql_v1").await?;
    let first = BTreeMap::from([(
        "proposal_review_a".to_owned(),
        "original receipt body".to_owned(),
    )]);
    let req = request(run, &stage, "original", 0, &[], &first);
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    let receipt = db::review_storage::candidates::accepted_receipt(&pool, run, "original")
        .await?
        .unwrap();
    let later = BTreeMap::from([("idea_brief".to_owned(), "later publication".to_owned())]);
    assert_eq!(
        outputs::commit(&pool, &request(run, &stage, "later", 1, &[], &later)).await?,
        2
    );
    sqlx::query("UPDATE stage_executions SET status='completed' WHERE id=$1")
        .bind(&stage)
        .execute(&pool)
        .await?;
    pg.close().await;
    pool.close().await;
    let reopened = crate::pg_fixture::registered(&url).await?;
    assert_eq!(outputs::commit(&reopened, &req).await?, 1);
    assert_eq!(
        db::review_storage::candidates::accepted_receipt(&reopened, run, "original")
            .await?
            .unwrap(),
        receipt
    );
    let altered = BTreeMap::from([("proposal_review_a".to_owned(), "different bytes".to_owned())]);
    assert!(matches!(
        outputs::commit(
            &reopened,
            &request(run, &stage, "original", 0, &[], &altered)
        )
        .await
        .unwrap_err()
        .downcast_ref(),
        Some(outputs::OutputError::IdempotencyConflict)
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_embedded_decision_history_keeps_original_local_and_indexes_exact_fragment(
) -> Result<()> {
    let source_directory = tempfile::tempdir()?;
    let (pool, run, stage) = setup_at(&format!(
        "{}",
        source_directory.path().join("forge.sqlite").display()
    ))
    .await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(4)).await?;
    db::review_storage::verify_backend(&pg).await?;
    db::review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, "postgresql_v1").await?;
    let proposal = BTreeMap::from([(
        "proposal_current".to_owned(),
        "reviewed proposal".to_owned(),
    )]);
    outputs::commit(&pool, &request(run, &stage, "proposal", 0, &[], &proposal)).await?;
    let source = outputs::read_at(&pool, run, "proposal_current", 1)
        .await?
        .unwrap();
    let decision = serde_json::json!({"schema_version":1,"run_id":run,"source_review_pass_id":"initial","item_id":"item-a","item_revision":1,"reviewed_proposal":{"run_id":run,"name":"proposal_current","producing_generation":1,"source_sha256":source.sha256},"issuer":{"type":"reviewer","agent_execution_id":"fixture-reviewer"},"review_pass_id":"followup","decision_id":"decision-a","expected_previous_decision_id":null,"criterion_results":[{"criterion_id":"criterion-a","status":"open","basis":"embeddedmarker remains open","evidence":[]}]});
    let body=serde_json::json!({"summary":"local author revision","review_item_decisions":[decision.clone()]}).to_string();
    let values = BTreeMap::from([("proposal_revision_summary".to_owned(), body.clone())]);
    outputs::commit(&pool, &request(run, &stage, "embedded", 1, &[], &values)).await?;
    let row:(String,String,Vec<u8>)=sqlx::query_as("SELECT source_sha256,selector,body FROM review_storage_decisions WHERE candidate_id=(SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1 AND manifest_json LIKE '%decision-a%')").bind(run.to_string()).fetch_one(&pg).await?;
    assert_eq!(row.0, db::evidence_spool::sha256_hex(body.as_bytes()));
    assert_eq!(row.1, "/review_item_decisions/0");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&row.2)?,
        decision
    );
    let moved:i64=sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_locations WHERE run_id=$1 AND name='proposal_revision_summary'").bind(run.to_string()).fetch_one(&pool).await?;
    assert_eq!(
        moved, 0,
        "the original non-review body remains on its local version path"
    );
    let event: i64 = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=2",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    let canonical = db::review_storage::decisions::read_fragment(
        &pool,
        run,
        "proposal_revision_summary",
        2,
        "decision-a",
    )
    .await?;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&canonical)?,
        decision
    );
    db::review_storage::recovery::archive_event(
        &pool,
        event,
        &crate::pg_fixture::archive_destination(&pool).await?,
    )
    .await
    .context("archive embedded decision")?;
    let backup = db::review_storage::recovery::begin_backup(
        &pool,
        &crate::pg_fixture::backup_destination(&pool).await?,
    )
    .await
    .context("begin embedded backup")?;
    let verified = db::review_storage::recovery::complete_backup(&pool, &backup)
        .await
        .context("capture and verify embedded backup")?;
    assert_eq!(verified.frontier, event);
    crate::pg_fixture::reject_other_backend(&pool,run).await?;
    assert_eq!(
        db::review_storage::decisions::read_fragment(
            &pool,
            run,
            "proposal_revision_summary",
            2,
            "decision-a"
        )
        .await?,
        canonical
    );
    assert!(crate::pg_fixture::repair(&pool,&backup.destination).await?.is_empty());
    let remote=db::review_storage::route(&pool,run).await?;
    assert_eq!(remote.backend, "postgresql_v1");
    assert_eq!(
        db::review_storage::decisions::read_fragment(
            &pool,
            run,
            "proposal_revision_summary",
            2,
            "decision-a"
        )
        .await?,
        canonical
    );
    db::review_storage::search::project_event(&pool, event).await?;
    let recipient = db::repos::review_source_access::Recipient::Principal {
        run_id: run,
        principal_id: "operator".to_owned(),
    };
    let page = db::review_storage::search::search(
        &pool,
        &recipient,
        &db::review_storage::search::SearchRequest {
            query: "embeddedmarker".to_owned(),
            language: "en".to_owned(),
            review_pass_id: Some("followup".to_owned()),
            limit: 10,
            cursor: None,
        },
    )
    .await?;
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].item_id, "item-a");
    pg.close().await;
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_revision_summary", 2)
            .await?
            .unwrap()
            .content,
        body
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_history_preserves_receipts_and_absences_across_cold_recovery() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let (pool,run,stage) = setup().await?;
    let first = BTreeMap::from([
        ("proposal_review_a".to_owned(), "legacy finding".to_owned()),
        (
            "proposal_review_a_human".to_owned(),
            "legacy companion".to_owned(),
        ),
    ]);
    let second = BTreeMap::from([("proposal_current".to_owned(), "legacy proposal".to_owned())]);
    let third = BTreeMap::from([("idea_brief".to_owned(), "legacy later snapshot".to_owned())]);
    for (generation, key, values) in [
        (1, "legacy-first", &first),
        (2, "legacy-second", &second),
        (3, "legacy-third", &third),
    ] {
        assert_eq!(outputs::commit(&pool,&request(run,&stage,key,generation-1,&[],values)).await?,generation);
    }
    sqlx::query("INSERT INTO workflow_output_absences(run_id,name,generation) VALUES($1,'proposal_review_a_human',3)").bind(run.to_string()).execute(&pool).await?;
    let approval = domain::ids::ApprovalId::new().to_string();
    sqlx::query(
        "INSERT INTO approvals(id,run_id,stage_id,requested_at) VALUES($1,$2,'review','now')",
    )
    .bind(&approval)
    .bind(run.to_string())
    .execute(&pool)
    .await?;
    let before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(before,3);
    let source = domain::review_context::SourceReference {
        run_id: run,
        name: "proposal_review_a".to_owned(),
        producing_generation: 1,
        source_sha256: db::evidence_spool::sha256_hex(b"legacy finding"),
    };
    let recipient = db::repos::review_source_access::Recipient::Principal {
        run_id: run,
        principal_id: "alice".to_owned(),
    };
    db::repos::review_source_access::configure(
        &pool,
        run,
        0,
        &[db::repos::review_source_access::PolicyRule {
            recipient: recipient.clone(),
            source_name: source.name.clone(),
            allowed: false,
        }],
    )
    .await?;
    let path=directory.path().join("sealed");
    let point=db::review_storage::recovery::cold::seal_owned(&pool,&path,None).await?;
    crate::pg_fixture::reject_other_backend(&pool,run).await?;
    pool.close().await;
    crate::pg_fixture::with_recovered(&path,&point,async |pool| {
        crate::pg_fixture::require_route(pool,run,1,"postgresql_v1").await?;
        assert_eq!(
            outputs::read_at(pool, run, "proposal_review_a", 2)
                .await?
                .unwrap()
                .generation,
            1
        );
        assert!(outputs::read_at(pool, run, "proposal_review_a_human", 3)
            .await?
            .is_none());
        assert!(outputs::read_artifact_uri(
            pool,
            run,
            &format!("chainworks://runs/{run}/workflow-outputs/2/proposal_review_a")
        )
        .await
        .is_err());
        assert_eq!(
            outputs::read_artifact_uri(
                pool,
                run,
                &format!("chainworks://runs/{run}/workflow-outputs/1/proposal_review_a")
            )
            .await?
            .content,
            "legacy finding"
        );
        assert_eq!(
            outputs::commit(pool, &request(run, &stage, "legacy-first", 0, &[], &first)).await?,
            1
        );
        let pin:(i64,i64)=sqlx::query_as("SELECT generation,observed_generation FROM workflow_approval_versions WHERE approval_id=$1").bind(&approval).fetch_one(pool).await?;
        assert_eq!(pin, (2, 3));
        assert!(db::repos::review_source_access::authorize(
            pool,
            &recipient,
            std::slice::from_ref(&source)
        )
        .await
        .is_err());
        let mut connection = pool.acquire().await?;
        assert_eq!(
            db::repos::review_context::verify_source_tx(&mut connection, &source)
                .await?
                .content,
            "legacy finding"
        );
    let after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(pool)
            .await?;
        assert_eq!(after,3,"replay appended duplicate acceptances");
        assert_eq!(outputs::current_generation(pool,run).await?,3);
        Ok(())
    }).await
}

#[test]
fn identical_embedded_decision_redelivery_is_idempotent_but_changed_payload_conflicts() -> Result<()>
{
    let run = RunId::new();
    let decision = serde_json::json!({"schema_version":1,"run_id":run,"source_review_pass_id":"origin","item_id":"item-a","item_revision":1,"reviewed_proposal":{"run_id":run,"name":"proposal_current","producing_generation":1,"source_sha256":"a".repeat(64)},"issuer":{"type":"reviewer","agent_execution_id":"reviewer-a"},"review_pass_id":"pass","decision_id":"same-decision","expected_previous_decision_id":null,"criterion_results":[{"criterion_id":"criterion-a","status":"open","basis":"same independent result","evidence":[]}]});
    let original = serde_json::json!({"review_item_decisions":[decision.clone(),decision.clone()]})
        .to_string();
    let outputs = BTreeMap::from([("proposal_review_a".to_owned(), original.clone())]);
    let extracted = db::review_storage::decisions::extract(run, &outputs)?;
    assert_eq!(
        extracted.fragments.len(),
        1,
        "a repeated identical decision has one immutable history record"
    );
    assert_eq!(extracted.bytes.len(), 1);
    let fragment = extracted.fragments.values().next().unwrap();
    assert_eq!(
        fragment.selector, "/review_item_decisions/0",
        "source binding preserves the first exact occurrence"
    );
    assert_eq!(
        fragment.source_sha256,
        db::evidence_spool::sha256_hex(original.as_bytes())
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(extracted.bytes.values().next().unwrap())?,
        decision
    );
    let mut changed = decision.clone();
    changed["criterion_results"][0]["basis"] = "different result".into();
    let conflict = BTreeMap::from([(
        "proposal_review_a".to_owned(),
        serde_json::json!({"review_item_decisions":[decision,changed]}).to_string(),
    )]);
    assert!(matches!(
        db::review_storage::decisions::extract(run, &conflict)
            .err()
            .expect("changed decision must conflict")
            .downcast_ref(),
        Some(db::review_storage::StorageError::Integrity)
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_transaction_validation_cache_miss_never_reads_disk_and_worker_prefetches(
) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let source_file = directory.path().join("source.sqlite");
    let archive=directory.path().join("restart-archive");
    let (pool, run, stage) = setup_at(&format!("{}", source_file.display())).await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(4)).await?;
    db::review_storage::verify_backend(&pg).await?;
    db::review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, "postgresql_v1").await?;
    let values = BTreeMap::from([(
        "proposal_review_a".to_owned(),
        "verified transaction bytes".to_owned(),
    )]);
    outputs::commit(
        &pool,
        &request(run, &stage, "cache-source", 0, &[], &values),
    )
    .await?;
    let (restarted,cleanup)=crate::pg_fixture::cold_unprimed(&pool,archive).await?;
    let pg=crate::pg_fixture::body_reader(&restarted,4).await?;
    let mut conn = restarted.acquire().await?;
    let root = db::review_storage::bodies::root_for_conn(&mut conn).await?;
    let location =
        db::review_storage::candidates::location_tx(&mut conn, run, "proposal_review_a", 1)
            .await?
            .unwrap();
    drop(conn);
    // Valid disk bytes deliberately bypass the memory cache. Reading them while
    // holding the writer would hide a cold-start miss and violate F3.
    let path = db::review_storage::bodies::path(&root, &location.reference)?;
    tokio::fs::create_dir_all(path.parent().unwrap()).await?;
    tokio::fs::write(&path, b"verified transaction bytes").await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "cache-miss",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&restarted, op, "test").await?;
    let result = outputs::read_at_conn(&mut tx, run, "proposal_review_a", 1).await;
    assert!(
        matches!(
            result
                .err()
                .and_then(|error| error.downcast::<db::review_storage::StorageError>().ok()),
            Some(db::review_storage::StorageError::Unavailable)
        ),
        "a cold transaction must defer prefetch even when matching bytes exist on disk"
    );
    tx.rollback().await?;
    let local_receipt = BTreeMap::from([(
        "git_push_receipt".to_owned(),
        "local-only recovery".to_owned(),
    )]);
    assert_eq!(
        outputs::commit(
            &restarted,
            &request(run, &stage, "local-cold-cache", 1, &[], &local_receipt)
        )
        .await?,
        2,
        "unrelated remote cache misses do not add a dependency to local-only outputs"
    );
    tokio::fs::remove_file(&path).await?;
    db::review_storage::install_backend(&restarted, pg.clone()).await?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let mut connection = restarted.acquire().await?;
        let result = outputs::read_at_conn(&mut connection, run, "proposal_review_a", 1).await;
        drop(connection);
        if let Ok(Some(record)) = result {
            assert_eq!(record.content, "verified transaction bytes");
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "bounded startup worker did not prefetch the accepted body"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // Neither dependency can satisfy the writer read: the file was removed
    // above and the PostgreSQL pool is now closed. Only verified memory can.
    pg.close().await;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        "cache-ready",
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&restarted, op, "test").await?;
    assert_eq!(
        outputs::read_at_conn(&mut tx, run, "proposal_review_a", 1)
            .await?
            .unwrap()
            .content,
        "verified transaction bytes"
    );
    tx.rollback().await?;
    assert!(
        matches!(
            outputs::read_at(&restarted, run, "proposal_review_a", 1)
                .await
                .err()
                .and_then(|error| error.downcast::<db::review_storage::StorageError>().ok()),
            Some(db::review_storage::StorageError::Unavailable)
        ),
        "ordinary reads still require the PostgreSQL record despite cached bytes"
    );
    db::review_storage::validation_prefetch::shutdown(&restarted).await?;
    restarted.close().await;
    cleanup.await??;
    pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_prefetch_poisoned_queue_does_not_starve_later_chunks_or_other_runs() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let (pool, run, stage) = setup_at(&format!(
        "{}",
        directory.path().join("source.sqlite").display()
    ))
    .await?;
    let pg = crate::pg_fixture::server_with(sqlx::postgres::PgPoolOptions::new().max_connections(8)).await?;
    db::review_storage::verify_backend(&pg).await?;
    db::review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, "postgresql_v1").await?;
    let values: BTreeMap<String, String> = (0..32)
        .map(|index| {
            (
                format!("proposal_review_{index:02}"),
                format!("accepted history {index:02}"),
            )
        })
        .collect();
    outputs::commit(
        &pool,
        &request(run, &stage, "poison-queue", 0, &[], &values),
    )
    .await?;
    let other = RunId::new();
    let idea = IdeaId::new().to_string();
    let other_stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'other run','test','now')")
        .bind(&idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES($1,$2,'running','wf','wf','unused','unused','now','review')").bind(other.to_string()).bind(idea).execute(&pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&other_stage).bind(other.to_string()).execute(&pool).await?;
    crate::pg_fixture::require_route(&pool, other, 1, "postgresql_v1").await?;
    let other_values = BTreeMap::from([(
        "proposal_review_other".to_owned(),
        "healthy independent run".to_owned(),
    )]);
    outputs::commit(
        &pool,
        &request(other, &other_stage, "other", 0, &[], &other_values),
    )
    .await?;
    let candidate: String = sqlx::query_scalar(
        "SELECT candidate_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=1",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    // Corruption is injected only after a verified restore. A corrupt
    // source archive is never accepted as a valid cold fixture.
    let (cold,cleanup)=crate::pg_fixture::cold_unprimed(&pool,directory.path().join("body-archive")).await?;
    let pg=crate::pg_fixture::body_reader(&cold,4).await?;
    // The first four requests always fail. Another sixteen permanent misses
    // keep the pending queue saturated even after healthy requests complete.
    sqlx::query("UPDATE review_storage_outputs SET body=$1 WHERE candidate_id=$2 AND name='proposal_review_00'").bind(b"corrupt".as_slice()).bind(&candidate).execute(&pg).await?;
    sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1 AND ((name>='proposal_review_01' AND name<'proposal_review_04') OR name>='proposal_review_16')").bind(&candidate).execute(&pg).await?;
    let mut conn = cold.acquire().await?;
    let root = db::review_storage::bodies::root_for_conn(&mut conn).await?;
    let later =
        db::review_storage::candidates::location_tx(&mut conn, run, "proposal_review_15", 1)
            .await?
            .unwrap();
    let independent =
        db::review_storage::candidates::location_tx(&mut conn, other, "proposal_review_other", 1)
            .await?
            .unwrap();
    let corrupt =
        db::review_storage::candidates::location_tx(&mut conn, run, "proposal_review_00", 1)
            .await?
            .unwrap();
    drop(conn);
    assert!(!db::review_storage::body_cache::contains(
        &root,
        &later.reference
    ));
    assert!(!db::review_storage::body_cache::contains(
        &root,
        &independent.reference
    ));
    for name in values.keys() {
        db::review_storage::validation_prefetch::request(&root, run, name, 1);
    }
    db::review_storage::install_backend(&cold, pg.clone()).await?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        if db::review_storage::body_cache::contains(&root, &later.reference)
            && db::review_storage::body_cache::contains(&root, &independent.reference)
        {
            break;
        }
        anyhow::ensure!(tokio::time::Instant::now()<deadline,"poisoned prefetch requests starved a healthy later chunk or an unqueued independent run");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        &*db::review_storage::body_cache::read(&root, &later.reference)?,
        b"accepted history 15"
    );
    assert_eq!(
        &*db::review_storage::body_cache::read(&root, &independent.reference)?,
        b"healthy independent run"
    );
    assert!(
        !db::review_storage::body_cache::contains(&root, &corrupt.reference),
        "a failed body remains unavailable instead of being marked warm"
    );
    db::review_storage::validation_prefetch::shutdown(&cold).await?;
    pg.close().await;
    cold.close().await;
    cleanup.await??;
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn system_approval_link_intent_survives_rollback_and_rejects_changed_basis() -> Result<()> {
    use db::repos::workflow_outputs::approval_link::{self, ApprovalLinkBasis};
    use domain::{
        approval::{Approval, ApprovalDecision},
        ids::{ApprovalId, StageExecutionId},
        review_context::SourceReference,
    };
    let directory = tempfile::tempdir()?;
    let url = format!(
        "{}",
        directory.path().join("approval-link.sqlite").display()
    );
    let (pool, run, stage) = setup_at(&url).await?;
    let values = BTreeMap::from([
        (
            "blocker_boundary_status".to_owned(),
            "status basis".to_owned(),
        ),
        (
            "blocker_boundary_approval_request".to_owned(),
            "request basis".to_owned(),
        ),
    ]);
    outputs::commit(&pool, &request(run, &stage, "basis", 0, &[], &values)).await?;
    sqlx::query("UPDATE stage_executions SET status='pending' WHERE id=$1")
        .bind(&stage)
        .execute(&pool)
        .await?;
    let basis = ApprovalLinkBasis {
        run_id: run,
        stage_execution_id: stage.parse::<StageExecutionId>()?,
        stage_id: "review".to_owned(),
        status: SourceReference {
            run_id: run,
            name: "blocker_boundary_status".to_owned(),
            producing_generation: 1,
            source_sha256: db::evidence_spool::sha256_hex(b"status basis"),
        },
        request: SourceReference {
            run_id: run,
            name: "blocker_boundary_approval_request".to_owned(),
            producing_generation: 1,
            source_sha256: db::evidence_spool::sha256_hex(b"request basis"),
        },
    };
    let proposed = Approval {
        id: ApprovalId::new(),
        run_id: run,
        stage_id: "review".to_owned(),
        decision: ApprovalDecision::Requested,
        requested_at: chrono::Utc::now(),
        decided_at: None,
        comment: None,
        expires_at: None,
    };
    let second = Approval {
        id: ApprovalId::new(),
        requested_at: chrono::Utc::now() + chrono::Duration::seconds(1),
        ..proposed.clone()
    };
    let (first, concurrent) = tokio::join!(
        approval_link::get_or_create(&pool, &basis, 1, &proposed),
        approval_link::get_or_create(&pool, &basis, 1, &second)
    );
    let first = first?;
    let concurrent = concurrent?;
    assert_eq!(first.approval.id, concurrent.approval.id);
    assert_eq!(
        first.approval.requested_at,
        concurrent.approval.requested_at
    );
    assert_eq!(first.expected_generation, 1);
    assert_eq!(
        db::repos::approvals::list_by_run(&pool, run).await?.len(),
        0,
        "private election creates no visible approval"
    );
    let outputs_map=BTreeMap::from([("blocker_boundary_approval_request".to_owned(),serde_json::json!({"approval_id":first.approval.id,"approval_requested_at":first.approval.requested_at}).to_string())]);
    let inputs = vec![
        "blocker_boundary_status".to_owned(),
        "blocker_boundary_approval_request".to_owned(),
    ];
    let key = format!("p094:{stage}:link");
    let req = request(
        run,
        &stage,
        &key,
        first.expected_generation,
        &inputs,
        &outputs_map,
    );
    let prepared = outputs::prepare(&pool, &req).await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        &key,
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert_eq!(outputs::commit_prepared_tx(&mut tx, &prepared).await?, 2);
    db::repos::approvals::insert_tx(&mut tx, &first.approval).await?;
    tx.rollback().await?;
    assert_eq!(outputs::current_generation(&pool, run).await?, 1);
    assert!(db::repos::approvals::list_by_run(&pool, run)
        .await?
        .is_empty());
    pool.close().await;
    let pool = crate::pg_fixture::registered(&url).await?;
    let sibling = BTreeMap::from([("unrelated".to_owned(), "independent publication".to_owned())]);
    outputs::commit(&pool, &request(run, &stage, "sibling", 1, &[], &sibling)).await?;
    let resumed = approval_link::get_or_create(&pool, &basis, 2, &second).await?;
    assert_eq!(
        resumed.approval.id, first.approval.id,
        "restart uses the original random identity"
    );
    assert_eq!(resumed.approval.requested_at, first.approval.requested_at);
    assert_eq!(
        resumed.expected_generation, 1,
        "the original request fingerprint keeps its frozen snapshot"
    );
    let prepared = outputs::prepare(&pool, &req).await?;
    let op = db::writer::class_a_operation(
        "workflow_outputs.commit",
        db::write_class::WriteLane::CriticalBarrier,
        &key,
    );
    let mut tx = db::writer::begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert_eq!(outputs::commit_prepared_tx(&mut tx, &prepared).await?, 3);
    db::repos::approvals::insert_tx(&mut tx, &resumed.approval).await?;
    tx.commit().await?;
    assert_eq!(
        db::repos::approvals::list_by_run(&pool, run).await?.len(),
        1
    );
    let changed = BTreeMap::from([(
        "blocker_boundary_status".to_owned(),
        "changed basis".to_owned(),
    )]);
    outputs::commit(
        &pool,
        &request(run, &stage, "changed-basis", 3, &[], &changed),
    )
    .await?;
    let mut changed_basis = basis.clone();
    changed_basis.status.producing_generation = 4;
    changed_basis.status.source_sha256 = db::evidence_spool::sha256_hex(b"changed basis");
    assert!(matches!(
        approval_link::get_or_create(&pool, &changed_basis, 4, &second)
            .await
            .err()
            .and_then(|error| error.downcast::<outputs::OutputError>().ok()),
        Some(outputs::OutputError::IdempotencyConflict)
    ));
    assert_eq!(
        db::repos::approvals::list_by_run(&pool, run).await?.len(),
        1
    );
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
