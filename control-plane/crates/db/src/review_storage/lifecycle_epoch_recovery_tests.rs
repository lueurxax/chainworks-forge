//! Run only against an explicitly supplied, isolated PostgreSQL fixture.
use super::*;
use crate::review_storage::bodies;

async fn fixture_pg(pool: &PgPool) -> Result<PgPool> {
    let pg=crate::pg_fixture::server().await?;
    reconnect(pool, &pg).await?;
    Ok(pg)
}

async fn reconnect(pool: &PgPool, pg: &PgPool) -> Result<()> {
    storage::install_backend(pool, pg.clone()).await?;
    let pg = pg.clone();
    storage::backend::register_native_backup_loader(
        pool,
        Arc::new(move || {
            let pool = pg.clone();
            Box::pin(async move { Ok(storage::backend::BackupSession { pool, native: true }) })
        }),
    )
    .await
}

async fn reopen(dir: &tempfile::TempDir, pg: &PgPool) -> Result<PgPool> {
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    reconnect(&pool, pg).await?;
    Ok(pool)
}

async fn stage(pool: &PgPool, run: domain::ids::RunId) -> Result<String> {
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(pool).await?;
    Ok(stage)
}

async fn extra_run(pool: &PgPool, first: domain::ids::RunId) -> Result<domain::ids::RunId> {
    let run = domain::ids::RunId::new();
    let idea = domain::ids::IdeaId::new();
    sqlx::query(
        "INSERT INTO ideas(id,title,body,created_at) VALUES($1,'other','independent','now')",
    )
    .bind(idea.to_string())
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) SELECT $1,$2,workflow_id,workflow_title,workspace_root,artifact_root,started_at FROM runs WHERE id=$3").bind(run.to_string()).bind(idea.to_string()).bind(first.to_string()).execute(pool).await?;
    Ok(run)
}

fn decision_output(run: domain::ids::RunId, summary: &str) -> String {
    serde_json::json!({
        "summary": summary,
        "review_item_decisions": [{
            "schema_version": 1, "run_id": run, "source_review_pass_id": "initial",
            "item_id": "item-a", "item_revision": 1, "review_pass_id": "review",
            "reviewed_proposal": { "run_id": run, "name": "proposal_current",
                "producing_generation": 1, "source_sha256": "a".repeat(64) },
            "issuer": { "type": "reviewer", "agent_execution_id": "fixture-reviewer" },
            "decision_id": "decision-a", "expected_previous_decision_id": null,
            "criterion_results": [{ "criterion_id": "criterion-a", "status": "open",
                "basis": "original decision", "evidence": [] }]
        }]
    })
    .to_string()
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rel006_restore_reconciles_current_pg_routes_with_local_history_at_backup() -> Result<()> {
    let (dir, pool, run) = super::super::tests::setup().await?;
    let pg = fixture_pg(&pool).await?;
    let stage_id = stage(&pool, run).await?;
    let name = "proposal_review_a";
    let original = decision_output(run, &"local external review at backup A".repeat(160));
    assert_eq!(
        publish(&pool, run, &stage_id, "original", name, &original).await?,
        1
    );
    let original_decision =
        storage::decisions::read_fragment(&pool, run, name, 1, "decision-a").await?;
    let receipt: String =
        sqlx::query_scalar("SELECT receipt_json FROM review_storage_acceptances WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    let root = owned_root(&pool, "backups").await?;
    let window =
        recovery::begin_backup(&pool, &root.join(uuid::Uuid::new_v4().to_string())).await?;
    recovery::complete_backup(&pool, &window).await?;
    let denied = Recipient::Principal {
        run_id: run,
        principal_id: "revoked".into(),
    };
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: denied.clone(),
            source_name: name.into(),
            allowed: false,
        }],
    )
    .await?;
    crate::pg_fixture::require_route(&pool,run,1,storage::POSTGRES_BACKEND).await?;
    // The later event has an independent verified archive. The independent
    // run has neither a copy at A nor an archive for its first generation.
    let values = BTreeMap::from([("proposal_review_b".into(), "dependent generation".into())]);
    outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage_id,
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "dependent",
            inputs: &[name.into()],
            outputs: &values,
        },
    )
    .await?;
    let b: i64 = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=2",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    archive_accepted_event(&pool, b).await?;
    let missing = extra_run(&pool, run).await?;
    let other_stage = stage(&pool, missing).await?;
    publish(
        &pool,
        missing,
        &other_stage,
        "missing",
        name,
        "G1 after backup, no archive",
    )
    .await?;
    crate::pg_fixture::require_route(&pool,missing,1,storage::POSTGRES_BACKEND).await?;
    let event: i64 = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=1",
    )
    .bind(missing.to_string())
    .fetch_one(&pool)
    .await?;
    archive_accepted_event(&pool, event).await?;
    let archived: String =
        sqlx::query_scalar("SELECT archive_path FROM public.review_storage_event_archives WHERE store_id=current_setting('chainworks.store_id') AND event_id=$1")
            .bind(event)
            .fetch_one(&pool)
            .await?;
    let offline_archive = dir.path().join("offline-archive");
    std::fs::rename(&archived, &offline_archive)?;
    let tracked = BTreeMap::from([(
        "proposal_review_later".into(),
        "depends on missing G1".into(),
    )]);
    outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: missing,
            stage_execution_id: &other_stage,
            agent_execution_id: None,
            expected_generation: 1,
            idempotency_key: "dependent",
            inputs: &[name.into()],
            outputs: &tracked,
        },
    )
    .await?;
    let dependent: i64 = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=2",
    )
    .bind(missing.to_string())
    .fetch_one(&pool)
    .await?;
    archive_accepted_event(&pool, dependent).await?;
    remove_history(&pg, run).await?;
    remove_history(&pg, missing).await?;
    pool.close().await;
    let pool = reopen(&dir, &pg).await?;
    let gaps = restore_last_verified_expected(&pool, &window.backup_id).await?;
    assert_eq!(
        gaps,
        vec![(missing.to_string(), 1), (missing.to_string(), 2)]
    );
    assert_eq!(storage::route(&pool, missing).await?.state, "held");
    assert_eq!(storage::route(&pool, run).await?.state, "active");
    let g1 = outputs::read_at(&pool, run, name, 2)
        .await
        .context("G1 moved to PG after the backup must exist on the active route")?
        .unwrap();
    assert_eq!((g1.generation, g1.content), (1, original));
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_b", 2)
            .await?
            .unwrap()
            .content,
        "dependent generation"
    );
    let after: String = sqlx::query_scalar(
        "SELECT receipt_json FROM review_storage_acceptances WHERE run_id=$1 AND generation=1",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        storage::decisions::read_fragment(&pool, run, name, 1, "decision-a").await?,
        original_decision
    );
    assert_eq!(after, receipt);
    assert_eq!(outputs::current_generation(&pool, run).await?, 2);
    std::fs::rename(offline_archive, archived)?;
    assert!(restore_last_verified_expected(&pool, &window.backup_id)
        .await?
        .is_empty());
    assert_eq!(storage::route(&pool, missing).await?.state, "active");
    assert_eq!(
        outputs::read_at(&pool, missing, name, 2)
            .await?
            .unwrap()
            .generation,
        1
    );
    assert_eq!(
        outputs::read_at(&pool, missing, "proposal_review_later", 2)
            .await?
            .unwrap()
            .content,
        "depends on missing G1"
    );
    let source = access::workflow_reference_at(&pool, run, name, 2).await?;
    assert!(access::authorize(&pool, &denied, &[source]).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn rel008_epoch_retry_retains_private_cleanup_until_restart() -> Result<()> {
    let (dir, pool, run) = super::super::tests::setup().await?;
    let pg = fixture_pg(&pool).await?;
    crate::pg_fixture::require_route(&pool, run, 1, storage::POSTGRES_BACKEND).await?;
    let stage_id = stage(&pool, run).await?;
    let name = "proposal_review_private";
    let shared = "proposal_review_shared";
    let values = BTreeMap::from([
        (
            "proposal_revision_summary".into(),
            decision_output(run, "local original of remote fragment"),
        ),
        (name.into(), "unique private scoped copy".into()),
        (shared.into(), "same scoped review".into()),
    ]);
    let req = CommitOutputs {
        run_id: run,
        stage_execution_id: &stage_id,
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "original",
        inputs: &[],
        outputs: &values,
    };
    outputs::prepare(&pool, &req).await?;
    let (old,json):(String,String)=sqlx::query_as("SELECT candidate_id,manifest_json FROM review_storage_candidates WHERE run_id=$1 AND idempotency_key='original'").bind(run.to_string()).fetch_one(&pool).await?;
    let manifest: storage::Manifest = serde_json::from_str(&json)?;
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let unique_path = bodies::path(&root, &manifest.outputs[name])?;
    let shared_path = bodies::path(&root, &manifest.outputs[shared])?;
    let decision_path = bodies::path(&root, &manifest.decisions.values().next().unwrap().body)?;
    assert!(!decision_path.exists() && !unique_path.exists() && !shared_path.exists());
    let decisions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.review_storage_decisions WHERE candidate_id=$1",
    ).bind(&old).fetch_one(&pg).await?;
    assert_eq!(decisions, manifest.decisions.len() as i64);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM review_storage_outputs WHERE candidate_id=$1"
        )
        .bind(&old)
        .fetch_one(&pg)
        .await?,
        2
    );
    crate::pg_fixture::interrupt_epoch(&pool,run).await?;
    let changed = BTreeMap::from([(name.into(), "different".into())]);
    assert!(outputs::commit(
        &pool,
        &CommitOutputs {
            outputs: &changed,
            ..req
        }
    )
    .await
    .unwrap_err()
    .downcast_ref::<outputs::OutputError>()
    .is_some_and(|e| matches!(e, outputs::OutputError::IdempotencyConflict)));
    // No lifecycle worker has run since the PG prepare. The immediate retry
    // must publish using the new PostgreSQL epoch and the original request key.
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    let live_shared = BTreeMap::from([(shared.into(), "same scoped review".into())]);
    outputs::prepare(
        &pool,
        &CommitOutputs {
            outputs: &live_shared,
            expected_generation: 1,
            idempotency_key: "shared-private",
            ..req
        },
    )
    .await?;
    pool.close().await;
    let pool = reopen(&dir, &pg).await?;
    let report = step(&pool).await?;
    assert_eq!(
        report.cleanup_completed, 1,
        "restart must own deletion of the displaced PostgreSQL candidate"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM review_storage_candidates WHERE candidate_id=$1"
        )
        .bind(&old)
        .fetch_one(&pg)
        .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM review_storage_outputs WHERE candidate_id=$1"
        )
        .bind(&old)
        .fetch_one(&pg)
        .await?,
        0
    );
    assert!(
        !unique_path.exists(),
        "the successor uses only its PostgreSQL body"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM review_storage_decisions WHERE candidate_id=$1"
        )
        .bind(&old)
        .fetch_one(&pg)
        .await?,
        0
    );
    assert!(!decision_path.exists());
    assert!(!shared_path.exists());
    let survivor: Vec<u8> = sqlx::query_scalar(
        "SELECT o.body FROM public.review_storage_outputs o
         JOIN public.publication_candidates c USING(candidate_id)
         WHERE c.store_id=current_setting('chainworks.store_id') AND c.run_id=$1
           AND c.idempotency_key='shared-private' AND c.state='prepared' AND o.name=$2",
    ).bind(run.to_string()).bind(shared).fetch_one(&pool).await?;
    assert_eq!(survivor, b"same scoped review");
    cleanup::finish_candidate(&pool, &old).await?;
    assert_eq!(
        outputs::read_at(&pool, run, name, 1)
            .await?
            .unwrap()
            .content,
        "unique private scoped copy"
    );
    assert_eq!(outputs::commit(&pool, &req).await?, 1);
    assert_eq!(outputs::current_generation(&pool, run).await?, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=$1"
        )
        .bind(run.to_string())
        .fetch_one(&pool)
        .await?,
        1
    );
    Ok(())
}

#[path = "lifecycle_producer_ownership_tests.rs"]
mod producer_ownership;
