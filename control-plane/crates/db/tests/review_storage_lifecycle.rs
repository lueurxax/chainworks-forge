use anyhow::Result;
use db::repos::review_source_access::Recipient;
use db::review_storage::search::{SearchIndex, SearchRequest};
use domain::ids::{IdeaId, RunId};

async fn run(pool: &sqlx::PgPool) -> Result<RunId> {
    let run = RunId::new();
    let idea = IdeaId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'lifecycle','test','now')")
        .bind(&idea)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'review_storage','review_storage','unused','unused','now')").bind(run.to_string()).bind(idea).execute(pool).await?;
    Ok(run)
}

#[tokio::test]
async fn review_storage_search_empty_native_snapshot_has_opaque_bound_cursor() -> Result<()> {
    let pool=crate::pg_fixture::registered("").await?;
    let run = run(&pool).await?;
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: "alice".into(),
    };
    let request = SearchRequest {
        query: "закрытый текст".into(),
        language: "ru".into(),
        review_pass_id: None,
        limit: 10,
        cursor: None,
    };
    let page=search::search_for_verification(&pool,&recipient,&request).await?;
    assert!(page.hits.is_empty());
    assert_eq!(page.coverage, "complete");
    assert_eq!(page.position.len(), 64);
    assert!(page.position.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(!page.position.contains(&run.to_string()));
    Ok(())
}

use db::{
    repos::{
        review_source_access::{self as access, PolicyRule},
        workflow_outputs::{self as outputs, CommitOutputs},
    },
    review_storage::{self as storage, recovery, search},
};
use domain::ids::StageExecutionId;
use std::{collections::BTreeMap, sync::Arc};
async fn setup(
) -> Result<(
    sqlx::PgPool,
    RunId,
    String,
    Option<sqlx::PgPool>,
    tempfile::TempDir,
)> {
    let dir = tempfile::tempdir()?;
    let pool = crate::pg_fixture::open(&format!(
        "{}",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let run = run(&pool).await?;
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    let pg=Some(crate::pg_fixture::server().await?);
    crate::pg_fixture::require_route(&pool,run,1,storage::POSTGRES_BACKEND).await?;
    Ok((pool, run, stage, pg, dir))
}
async fn publish(
    pool: &sqlx::PgPool,
    run: RunId,
    stage: &str,
    key: &str,
    name: &str,
    text: &str,
    inputs: &[String],
) -> Result<i64> {
    let generation = outputs::current_generation(pool, run).await?;
    let values = BTreeMap::from([(name.into(), text.into())]);
    outputs::commit(
        pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: stage,
            agent_execution_id: None,
            expected_generation: generation,
            idempotency_key: key,
            inputs,
            outputs: &values,
        },
    )
    .await
}
fn who(run: RunId, name: &str) -> Recipient {
    Recipient::Principal {
        run_id: run,
        principal_id: name.into(),
    }
}
fn query(text: &str, limit: u32, cursor: Option<String>) -> SearchRequest {
    SearchRequest {
        query: text.into(),
        language: "auto".into(),
        review_pass_id: None,
        limit,
        cursor,
    }
}
async fn index_all(pool: &sqlx::PgPool, run: RunId) -> Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 ORDER BY event_id",
    )
    .bind(run.to_string())
    .fetch_all(pool)
    .await?;
    for id in ids {
        search::project_event(pool, id).await?;
    }
    Ok(())
}

#[tokio::test]
async fn postgres_private_fts_enforces_multisource_intersection_and_frozen_cursor(
) -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    search_policy_case(&pool, run, &stage).await
}
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_native_gin_enforces_multisource_intersection_and_frozen_cursor() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    search_policy_case(&pool, run, &stage).await
}

#[tokio::test]
async fn bounded_history_read_reuses_only_a_sufficient_accepted_candidate_lease() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    let name = "proposal_review_lease";
    let generation = publish(&pool, run, &stage, "lease", name, "retained body", &[]).await?;
    let candidate: String = sqlx::query_scalar(
        "SELECT candidate_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=$2",
    )
    .bind(run.to_string())
    .bind(generation)
    .fetch_one(&pool)
    .await?;
    // The PostgreSQL reader holds the candidate row through verification.
    // Prove it at a real body read for both a long lease and an expired one.
    let observer = crate::pg_fixture::server().await?;
    for lease in [chrono::Utc::now().timestamp_millis() + 60_000, 0] {
        let changed = sqlx::query(
            "UPDATE review_storage_candidates SET lease_until_ms=$1 WHERE candidate_id=$2",
        ).bind(lease).bind(&candidate).execute(&pool).await?;
        assert_eq!(changed.rows_affected(), 1);
        let mut barrier = observer.begin().await?;
        sqlx::query("LOCK TABLE public.review_storage_outputs IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *barrier).await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *barrier).await?;
        let reader = pool.clone();
        let task = tokio::spawn(async move {
            search::read_accepted_bytes(&reader, run, name, generation).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM pg_locks WHERE NOT granted
                     AND relation='public.review_storage_outputs'::regclass
                     AND mode='AccessShareLock' AND $1=ANY(pg_blocking_pids(pid)))",
                ).bind(pid).fetch_one(&observer).await?;
                if blocked { break anyhow::Ok(()); }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }).await??;
        let probe = "SELECT candidate_id FROM public.publication_candidates
                     WHERE store_id=current_setting('chainworks.store_id') AND candidate_id=$1
                     FOR UPDATE NOWAIT";
        let busy = sqlx::query_scalar::<_, String>(probe).bind(&candidate)
            .fetch_one(&pool).await.unwrap_err();
        assert_eq!(busy.as_database_error().and_then(|e| e.code()).as_deref(), Some("55P03"));
        barrier.rollback().await?;
        assert_eq!(task.await??, b"retained body");
        assert_eq!(sqlx::query_scalar::<_, String>(probe).bind(&candidate)
            .fetch_one(&pool).await?, candidate);
    }
    observer.close().await;
    sqlx::query("INSERT INTO review_storage_cleanup(candidate_id,state,marked_at_ms) VALUES($1,'deleting',0)")
        .bind(&candidate).execute(&pool).await?;
    let error = search::read_accepted_bytes(&pool, run, name, generation)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "accepted_data_missing");
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_retained_bytes_are_readable_while_the_command_writer_is_busy() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    let name = "proposal_review_lease";
    let body = "retained original bytes";
    let generation = publish(&pool, run, &stage, "exact", name, body, &[]).await?;
    let writer =
        db::writer::begin_repository_transaction(&pool, "review_storage.reader_pin").await?;
    let result = tokio::time::timeout(
        storage::REMOTE_DEADLINE,
        search::read_accepted_bytes(&pool, run, name, generation),
    )
    .await;
    writer.rollback().await?;
    assert_eq!(result??, body.as_bytes());
    Ok(())
}

async fn search_policy_case(pool: &sqlx::PgPool, run: RunId, stage: &str) -> Result<()> {
    let alice = who(run, "alice");
    let bob = who(run, "bob");
    publish(
        pool,
        run,
        stage,
        "a",
        "proposal_review_a",
        "поиск finding alpha",
        &[],
    )
    .await?;
    publish(
        pool,
        run,
        stage,
        "b",
        "proposal_review_b",
        "поиск finding beta",
        &[],
    )
    .await?;
    publish(
        pool,
        run,
        stage,
        "secret",
        "proposal_review_secret",
        "forbiddenword секрет",
        &[],
    )
    .await?;
    publish(
        pool,
        run,
        stage,
        "combined",
        "score_lift_backlog",
        "forbiddenword combined",
        &["proposal_review_a".into(), "proposal_review_secret".into()],
    )
    .await?;
    access::configure(
        pool,
        run,
        0,
        &[PolicyRule {
            recipient: bob.clone(),
            source_name: "proposal_review_secret".into(),
            allowed: false,
        }],
    )
    .await?;
    index_all(pool, run).await?;
    let denied = search::search(pool, &bob, &query("forbiddenword", 1, None)).await?;
    let absent = search::search(pool, &bob, &query("notpresentanywhere", 1, None)).await?;
    assert_eq!(
        (
            denied.total,
            denied.hits.len(),
            denied.coverage,
            denied.next_cursor
        ),
        (
            absent.total,
            absent.hits.len(),
            absent.coverage,
            absent.next_cursor
        )
    );
    let allowed = search::search(pool, &alice, &query("forbiddenword", 100, None)).await?;
    assert_eq!(
        allowed.total, 2,
        "the combined segment requires both native sources"
    );
    assert!(allowed.hits.iter().any(|h| h.snippet.contains("combined")));
    let first = search::search(pool, &bob, &query("finding", 1, None)).await?;
    assert_eq!(first.total, 2);
    let cursor = first.next_cursor.clone().unwrap();
    publish(
        pool,
        run,
        stage,
        "later",
        "proposal_review_later",
        "finding later",
        &[],
    )
    .await?;
    index_all(pool, run).await?;
    let next = search::search(pool, &bob, &query("finding", 1, Some(cursor.clone()))).await?;
    assert_eq!(next.position, first.position);
    assert_eq!(next.total, 2);
    assert_ne!(first.hits[0].uri, next.hits[0].uri);
    assert!(next.next_cursor.is_none());
    let mut fresh = search::search(pool, &bob, &query("finding", 1, None)).await?;
    assert_eq!(fresh.total, 3);
    let mut request = query("finding", 1, fresh.next_cursor.take());
    assert!(search::search(pool, &alice, &request)
        .await
        .unwrap_err()
        .to_string()
        .contains("search_snapshot_expired"));
    access::configure(
        pool,
        run,
        1,
        &[PolicyRule {
            recipient: bob.clone(),
            source_name: "proposal_review_b".into(),
            allowed: false,
        }],
    )
    .await?;
    assert!(search::search(pool, &bob, &request)
        .await
        .unwrap_err()
        .to_string()
        .contains("search_snapshot_expired"));
    request.cursor = None;
    let new = search::search(pool, &bob, &request).await?;
    assert_eq!(new.total, 2);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_projection_out_of_order_duplicate_and_restart_has_contiguous_checkpoint(
) -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    publish(
        &pool,
        run,
        &stage,
        "a",
        "proposal_review_a",
        "earliestneedle",
        &[],
    )
    .await?;
    publish(
        &pool,
        run,
        &stage,
        "b",
        "proposal_review_b",
        "latestneedle",
        &[],
    )
    .await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 ORDER BY event_id",
    )
    .bind(run.to_string())
    .fetch_all(&pool)
    .await?;
    assert_eq!(search::project_event(&pool, ids[1]).await?, 0);
    assert_eq!(search::project_event(&pool, ids[1]).await?, 0);
    let page = search::search(
        &pool,
        &who(run, "alice"),
        &query("earliestneedle", 10, None),
    )
    .await?;
    assert!(page.hits.is_empty());
    assert_eq!(page.coverage, "lagging");
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_a", 2)
            .await?
            .unwrap()
            .generation,
        1
    );
    assert_eq!(search::project_event(&pool, ids[0]).await?, ids[1]);
    let page = search::search(
        &pool,
        &who(run, "alice"),
        &query("earliestneedle", 10, None),
    )
    .await?;
    assert_eq!(page.total, 1);
    assert_eq!(page.coverage, "complete");
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_backup_verified_a_archive_b_and_missing_b_produces_explicit_hold() -> Result<()> {
    let budgets = registered_trial_budgets()?;
    let (pool, run, stage, pg, dir) = setup().await?;
    let pg = pg.unwrap();
    let available_disk_bytes = measured_free_disk_bytes(dir.path())?;
    assert!(
        available_disk_bytes >= budgets.min_free_disk_bytes,
        "approved minimum free disk exceeded"
    );
    publish(
        &pool,
        run,
        &stage,
        "a",
        "proposal_review_a",
        "backup original A",
        &[],
    )
    .await?;
    let backup_started = std::time::Instant::now();
    let window = recovery::begin_backup(&pool, &crate::pg_fixture::backup_destination(&pool).await?).await?;
    let resumed = recovery::pending_backup(&pool).await?.unwrap();
    assert_eq!(resumed.backup_id, window.backup_id);
    assert!(publish(
        &pool,
        run,
        &stage,
        "blocked",
        "proposal_review_blocked",
        "must wait",
        &[]
    )
    .await
    .is_err());
    let receipt = recovery::complete_backup(&pool, &resumed).await?;
    let backup_pause_ms = backup_started.elapsed().as_secs_f64() * 1000.0;
    assert!(
        backup_pause_ms <= budgets.backup_pause_ms as f64,
        "approved backup window exceeded"
    );
    assert_eq!(receipt.frontier, 1);
    let last: Option<String> = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_optional(&pool)
    .await?;
    assert_eq!(last, Some(receipt.backup_id.clone()));
    let restricted = who(run, "revoked-after-backup");
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: restricted.clone(),
            source_name: "proposal_review_a".into(),
            allowed: false,
        }],
    )
    .await?;

    publish(
        &pool,
        run,
        &stage,
        "b",
        "proposal_review_b",
        "after backup B",
        &[],
    )
    .await?;
    let b: i64 = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=2",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    let archived = crate::pg_fixture::archive_destination(&pool).await?;
    recovery::archive_event(&pool, b, &archived).await?;
    let archive_loss_interval_ms:i64=sqlx::query_scalar("SELECT r.verified_at_ms-a.accepted_at_ms FROM public.review_storage_event_archives r JOIN review_storage_acceptances a USING(event_id) WHERE r.store_id=current_setting('chainworks.store_id') AND r.event_id=$1").bind(b).fetch_one(&pool).await?;
    assert!(
        (0..=budgets.rpo_ms as i64).contains(&archive_loss_interval_ms),
        "approved RPO exceeded"
    );
    let b_id: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE event_id=$1")
            .bind(b)
            .fetch_one(&pool)
            .await?;
    sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1")
        .bind(&b_id)
        .execute(&pg)
        .await?;
    sqlx::query("DELETE FROM review_storage_candidates WHERE candidate_id=$1")
        .bind(&b_id)
        .execute(&pg)
        .await?;
    let archived_restore_started = std::time::Instant::now();
    assert!(
        crate::pg_fixture::repair(&pool,&receipt.destination)
            .await?
            .is_empty()
    );
    let restore_with_archive_ms = archived_restore_started.elapsed().as_secs_f64() * 1000.0;
    assert!(
        restore_with_archive_ms <= budgets.rto_ms as f64,
        "approved RTO exceeded"
    );
    let reference = access::workflow_reference_at(&pool, run, "proposal_review_a", 2).await?;
    assert!(
        access::authorize(&pool, &restricted, std::slice::from_ref(&reference))
            .await
            .is_err()
    );
    access::authorize(&pool, &who(run, "still-authorized"), &[reference]).await?;
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_b", 2)
            .await?
            .unwrap()
            .content,
        "after backup B"
    );
    publish(
        &pool,
        run,
        &stage,
        "c",
        "proposal_review_c",
        "unarchived C",
        &[],
    )
    .await?;
    let c_id: String = sqlx::query_scalar(
        "SELECT candidate_id FROM review_storage_acceptances WHERE run_id=$1 AND generation=3",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1")
        .bind(&c_id)
        .execute(&pg)
        .await?;
    sqlx::query("DELETE FROM review_storage_candidates WHERE candidate_id=$1")
        .bind(&c_id)
        .execute(&pg)
        .await?;
    let unarchived_accepted_at_ms: i64 = sqlx::query_scalar(
        "SELECT accepted_at_ms FROM review_storage_acceptances WHERE run_id=$1 AND generation=3",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    let loss_without_archive_ms = chrono::Utc::now().timestamp_millis() - unarchived_accepted_at_ms;
    assert!(
        (0..=budgets.rpo_ms as i64).contains(&loss_without_archive_ms),
        "isolated trial's unarchived loss interval exceeded RPO"
    );
    let missing_restore_started = std::time::Instant::now();
    let gaps = crate::pg_fixture::repair(&pool,&receipt.destination).await?;
    let restore_without_archive_ms = missing_restore_started.elapsed().as_secs_f64() * 1000.0;
    assert!(
        restore_without_archive_ms <= budgets.rto_ms as f64,
        "approved RTO exceeded"
    );
    assert_eq!(gaps, vec![(run.to_string(), 3)]);
    assert_eq!(storage::route(&pool, run).await?.state, "held");
    // A failed/interrupted next window must never replace the independently verified A.
    let second = recovery::begin_backup(&pool, &dir.path().join("backup-second")).await?;
    recovery::cancel_backup(&pool, &second.backup_id).await?;
    let last: String = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(last, receipt.backup_id);
    if let Some(directory) = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_RUNTIME_REPORT") {
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(receipt.destination.join("manifest.json"))?)?;
        let seal=&manifest["seal"];
        let hash=seal["sha256"].as_str().unwrap();
        let raw=std::fs::read(receipt.destination.join("execution").join(hash))?;
        assert_eq!(db::evidence_spool::sha256_hex(&raw),hash);
        let record:serde_json::Value=serde_json::from_slice(&raw)?;
        let mut verified_body_bytes=0_u64;
        for candidate in record["image"]["candidates"].as_array().unwrap() {
            for output in candidate["outputs"].as_array().unwrap() {
                let body:Vec<u8>=serde_json::from_value(output["bytes"].clone())?;
                assert_eq!(db::evidence_spool::sha256_hex(&body),output["body_ref"]["sha256"]);
                verified_body_bytes+=body.len() as u64;
            }
        }
        assert_eq!(verified_body_bytes,b"backup original A".len() as u64);
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory)?;
        let report = serde_json::json!({"contract":"review_storage_v1","case":"native_backup_archive_and_explicit_gap","run_id":run.to_string(),"backup_id":receipt.backup_id,"measured_at_ms":chrono::Utc::now().timestamp_millis(),"budgets":budgets,"backup_pause_ms":backup_pause_ms,"restore_with_archive_ms":restore_with_archive_ms,"restore_without_archive_ms":restore_without_archive_ms,"archive_loss_interval_ms":archive_loss_interval_ms,"loss_without_archive_ms":loss_without_archive_ms,"backup_frontier_event":receipt.frontier,"restored_generations_with_archive":[1,2],"restored_generations_without_archive":[1,2],"missing_generations_without_archive":[3],"verified_body_bytes":verified_body_bytes,"available_disk_bytes":available_disk_bytes,"backup_bytes":directory_bytes(&receipt.destination)?,"receipt_manifest_hash":receipt.manifest_hash,"independent_restore_verified_at_ms":receipt.verified_at_ms,"post_backup_revocation_preserved":true,"previous_verified_backup_preserved":true});
        std::fs::write(
            directory.join("recovery-measurements.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_epoch_preserves_snapshot_producer_receipts_policy_and_optional_absence(
) -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    publish(
        &pool,
        run,
        &stage,
        "a",
        "proposal_review_a",
        "producing G1",
        &[],
    )
    .await?;
    publish(
        &pool,
        run,
        &stage,
        "b",
        "proposal_review_b",
        "snapshot G2",
        &[],
    )
    .await?;
    let before = outputs::read_at(&pool, run, "proposal_review_a", 2)
        .await?
        .unwrap();
    assert_eq!(before.generation, 1);
    crate::pg_fixture::reject_other_backend(&pool,run).await?;
    let receipt=crate::pg_fixture::interrupt_epoch(&pool,run).await?;
    assert_eq!(receipt.backend,storage::POSTGRES_BACKEND);
    let after = outputs::read_at(&pool, run, "proposal_review_a", 2)
        .await?
        .unwrap();
    assert_eq!(
        (after.generation, after.content),
        (1, "producing G1".into())
    );
    assert!(outputs::read_artifact_uri(
        &pool,
        run,
        &format!("chainworks://runs/{run}/workflow-outputs/2/proposal_review_a")
    )
    .await
    .is_err());
    let replay=storage::route(&pool,run).await?;
    assert_eq!(receipt,replay);
    assert!(crate::pg_fixture::race_epoch(&pool,run,receipt.epoch-1,"active","held").await.is_err());
    let actor = who(run, "restricted");
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: actor.clone(),
            source_name: "proposal_review_a".into(),
            allowed: false,
        }],
    )
    .await?;
    let reference = access::workflow_reference_at(&pool, run, "proposal_review_a", 2).await?;
    assert!(access::authorize(&pool, &actor, &[reference])
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_cleanup_lease_tombstone_and_scope_protect_shared_bytes() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    let values = BTreeMap::from([("proposal_review_a".into(), "same scoped bytes".into())]);
    for key in ["first", "shared"] {
        outputs::prepare(
            &pool,
            &CommitOutputs {
                run_id: run,
                stage_execution_id: &stage,
                agent_execution_id: None,
                expected_generation: 0,
                idempotency_key: key,
                inputs: &[],
                outputs: &values,
            },
        )
        .await?;
    }
    let first:String=sqlx::query_scalar("SELECT candidate_id FROM review_storage_candidates WHERE run_id=$1 AND idempotency_key='first'").bind(run.to_string()).fetch_one(&pool).await?;
    assert!(!storage::cleanup::mark_candidate(&pool, &first).await?);
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=$1")
        .bind(&first)
        .execute(&pool)
        .await?;
    assert!(storage::cleanup::mark_candidate(&pool, &first).await?);
    storage::cleanup::finish_candidate(&pool, &first).await?;
    assert!(!storage::cleanup::mark_candidate(&pool, &first).await?);
    let stale_marks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_storage_cleanup_objects WHERE candidate_id=$1",
    )
    .bind(&first)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        stale_marks, 0,
        "cleanup retry cannot strand an object tombstone"
    );
    let shared:String=sqlx::query_scalar("SELECT manifest_json FROM review_storage_candidates WHERE run_id=$1 AND idempotency_key='shared'").bind(run.to_string()).fetch_one(&pool).await?;
    let manifest: storage::Manifest = serde_json::from_str(&shared)?;
    let reference = &manifest.outputs["proposal_review_a"];
    let bytes: Vec<u8> = sqlx::query_scalar(
        "SELECT b.body FROM public.publication_candidates c
         JOIN public.review_storage_outputs b USING(candidate_id)
         WHERE c.store_id=current_setting('chainworks.store_id') AND c.run_id=$1
           AND c.idempotency_key='shared' AND c.state='prepared'
           AND b.name='proposal_review_a' AND b.sha256=$2 AND b.access_scope_id=$3",
    ).bind(run.to_string()).bind(&reference.sha256).bind(&reference.access_scope_id)
        .fetch_one(&pool).await?;
    assert_eq!(bytes, b"same scoped bytes");
    // Completed cleanup preserves the original operation and permits identical rematerialization.
    outputs::prepare(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "first",
            inputs: &[],
            outputs: &values
        }
    )
    .await?;
    let committed = outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "shared",
            inputs: &[],
            outputs: &values,
        },
    )
    .await?;
    assert_eq!(committed, 1);
    let accepted: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    assert!(!storage::cleanup::mark_candidate(&pool, &accepted).await?);
    Ok(())
}

#[tokio::test]
async fn postgres_search_snapshot_expires_from_original_deadline() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    for name in ["proposal_review_a", "proposal_review_b"] {
        publish(&pool, run, &stage, name, name, "finding", &[]).await?;
    }
    index_all(&pool, run).await?;
    let recipient = who(run, "alice");
    let page = search::search(&pool, &recipient, &query("finding", 1, None)).await?;
    let cursor = page.next_cursor.unwrap();
    let expired=sqlx::query("UPDATE public.review_storage_search_snapshots s SET expires_at_ms=0
        FROM public.review_storage_search_continuations c
        WHERE s.store_id=current_setting('chainworks.store_id') AND c.store_id=s.store_id
          AND s.token=c.snapshot_token AND c.token=$1")
        .bind(&cursor).execute(&pool).await?;
    assert_eq!(expired.rows_affected(),1);
    assert!(
        search::search(&pool, &recipient, &query("finding", 1, Some(cursor)))
            .await
            .unwrap_err()
            .to_string()
            .contains("search_snapshot_expired")
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_search_runtime_role_requires_no_schema_creation_privilege() -> Result<()> {
    use std::str::FromStr;
    let (pool, run, stage, pg, _dir) = setup().await?;
    let admin = pg.unwrap();
    publish(
        &pool,
        run,
        &stage,
        "a",
        "proposal_review_a",
        "leastprivilegeneedle",
        &[],
    )
    .await?;
    index_all(&pool, run).await?;
    let role = format!("review_storage_runtime_{}", uuid::Uuid::new_v4().simple());
    let sql=format!("CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE; GRANT USAGE ON SCHEMA public TO {role}; GRANT SELECT ON review_storage_search_segments,review_storage_search_applied,review_storage_projection_cursors_v1 TO {role}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&admin)
        .await?;
    let options=(*admin.connect_options()).clone().username(&role);
    let runtime = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let result = async {
        let denied = sqlx::query("CREATE TABLE review_storage_runtime_must_not_create(i INTEGER)")
            .execute(&runtime)
            .await;
        assert!(denied.is_err());
        SearchIndex::postgresql(runtime.clone()).await?;
        let owner=db::session_store::connection::identity(&mut *pool.acquire().await?).await?;
        let matches:i64=sqlx::query_scalar("SELECT count(*) FROM public.review_storage_search_segments
              WHERE store_id=$1 AND run_id=$2 AND search_vector @@ plainto_tsquery('simple',$3)")
            .bind(owner).bind(run.to_string()).bind("leastprivilegeneedle").fetch_one(&runtime).await?;
        assert_eq!(matches,1);
        let page=search::search_for_verification(&pool,&who(run,"alice"),&query("leastprivilegeneedle",10,None)).await?;
        assert_eq!(page.total, 1);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    runtime.close().await;
    let cleanup = format!("DROP OWNED BY {role}; DROP ROLE {role}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(cleanup.as_str()))
        .execute(&admin)
        .await?;
    result
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_projector_worker_isolates_broken_run_and_stops_on_shutdown() -> Result<()> {
    let (pool, broken, broken_stage, pg, _dir) = setup().await?;
    let pg = pg.unwrap();
    publish(
        &pool,
        broken,
        &broken_stage,
        "broken",
        "proposal_review_broken",
        "unavailable marker",
        &[],
    )
    .await?;
    let candidate: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE run_id=$1")
            .bind(broken.to_string())
            .fetch_one(&pool)
            .await?;
    sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1")
        .bind(candidate)
        .execute(&pg)
        .await?;
    let healthy = run(&pool).await?;
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(healthy.to_string()).execute(&pool).await?;
    crate::pg_fixture::require_route(&pool, healthy, 1, "postgresql_v1").await?;
    publish(
        &pool,
        healthy,
        &stage,
        "healthy",
        "proposal_review_healthy",
        "healthyworkermarker",
        &[],
    )
    .await?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(search::run_projector(pool.clone(), shutdown));
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let page = search::search(
                &pool,
                &who(healthy, "alice"),
                &query("healthyworkermarker", 10, None),
            )
            .await?;
            if page.total == 1 && page.coverage == "complete" {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await;
    stop.send(true)?;
    tokio::time::timeout(std::time::Duration::from_secs(2), worker).await??;
    result??;
    let checkpoint: i64 = sqlx::query_scalar(
        "SELECT coalesce((SELECT checkpoint FROM public.review_storage_projection_cursors_v1 WHERE database_id=current_setting('chainworks.store_id')),0)",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        checkpoint, 0,
        "a later healthy run does not close an earlier missing accepted event"
    );
    let page = search::search(
        &pool,
        &who(broken, "alice"),
        &query("unavailable", 10, None),
    )
    .await?;
    assert!(page.hits.is_empty());
    assert_eq!(page.coverage, "lagging");
    Ok(())
}

async fn publish_optional_agent(
    pool: &sqlx::PgPool,
    run: RunId,
    stage: &str,
    key: &str,
    base: i64,
    with_optional: bool,
) -> Result<i64> {
    let agent = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("UPDATE runs SET status='running',current_state='review' WHERE id=$1")
        .bind(run.to_string())
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES($1,$2,$3,'reviewer','fixture','running','now')").bind(&agent).bind(stage).bind(stage).execute(pool).await?;
    let payload = serde_json::json!({"task_name":"review","agent_id":"reviewer","stage_execution_id":stage,"task_inputs":[],"task_outputs":["proposal_review_a","proposal_review_optional"],"declared_outputs":[{"output_name":"proposal_review_a","companion_output_name":"proposal_review_optional"}],"workflow_output_generation":base,"workflow_output_execution":agent,"workflow_data_plane":"forge_api_v1","run_id":run,"stage_id":"review",
        "p058_claimed":{"agent_execution_id":agent,"artifact_claim_key":{
            "run_id":run,"stage_execution_id":stage,"owner_kind":"stage_execution",
            "owner_id":stage,"agent_execution_id":agent,"source_work_item_id":agent
        }}});
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,attempt_count,created_at,scheduled_at) VALUES($1,'invoke_agent',$2,'running',$3,'review',1,'now','now')").bind(&agent).bind(payload.to_string()).bind(run.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES($1,$2,$2,$3,$3,'now','now')").bind(run.to_string()).bind(stage).bind(&agent).execute(pool).await?;
    let mut values = BTreeMap::from([("proposal_review_a".into(), format!("required {key}"))]);
    if with_optional {
        values.insert(
            "proposal_review_optional".into(),
            "optional original bytes".into(),
        );
    }
    outputs::commit(
        pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: stage,
            agent_execution_id: Some(&agent),
            expected_generation: base,
            idempotency_key: key,
            inputs: &[],
            outputs: &values,
        },
    )
    .await
}
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_repair_checks_native_optional_absence_and_historical_approval() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    publish(
        &pool,
        run,
        &stage,
        "proposal",
        "proposal_current",
        "proposal local truth",
        &[],
    )
    .await?;
    assert_eq!(
        publish_optional_agent(&pool, run, &stage, "first-review", 1, true).await?,
        2
    );
    publish(
        &pool,
        run,
        &stage,
        "independent",
        "proposal_review_b",
        "unrelated G3",
        &[],
    )
    .await?;
    let approval = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES($1,$2,'review','requested','now')").bind(&approval).bind(run.to_string()).execute(&pool).await?;
    assert_eq!(
        publish_optional_agent(&pool, run, &stage, "second-review", 3, false).await?,
        4
    );
    assert!(outputs::read_at(&pool, run, "proposal_review_optional", 4)
        .await?
        .is_none());
    let pinned: (i64, i64) = sqlx::query_as(
        "SELECT generation,observed_generation FROM workflow_approval_versions WHERE approval_id=$1",
    )
    .bind(&approval)
    .fetch_one(&pool)
    .await?;
    assert_eq!(pinned, (1, 3));
    let receipt=crate::pg_fixture::backup_destination(&pool).await?;
    let window=recovery::begin_backup(&pool,&receipt).await?;
    let receipt=recovery::complete_backup(&pool,&window).await?;
    assert_eq!(receipt.frontier, 4);
    let visible = outputs::read_at(&pool, run, "proposal_review_optional", 3)
        .await?
        .unwrap();
    assert_eq!(
        (visible.generation, visible.content),
        (2, "optional original bytes".into())
    );
    assert!(outputs::read_at(&pool, run, "proposal_review_optional", 4)
        .await?
        .is_none());
    assert!(outputs::read_artifact_uri(
        &pool,
        run,
        &format!("chainworks://runs/{run}/workflow-outputs/3/proposal_review_optional")
    )
    .await
    .is_err());
    assert_eq!(sqlx::query_as::<_,(i64,i64)>("SELECT generation,observed_generation FROM workflow_approval_versions WHERE approval_id=$1").bind(approval).fetch_one(&pool).await?,pinned);
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_current", 4)
            .await?
            .unwrap()
            .content,
        "proposal local truth"
    );
    crate::pg_fixture::reject_other_backend(&pool,run).await?;
    assert!(crate::pg_fixture::repair(&pool,&receipt.destination).await?.is_empty());
    let back=receipt;
    assert_eq!(back.frontier, 4);
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_optional", 3)
            .await?
            .unwrap()
            .generation,
        2
    );
    assert!(outputs::read_at(&pool, run, "proposal_review_optional", 4)
        .await?
        .is_none());
    Ok(())
}

fn directory_bytes(path: &std::path::Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        total += if metadata.is_dir() {
            directory_bytes(&entry.path())?
        } else {
            metadata.len()
        };
    }
    Ok(total)
}

#[tokio::test]
async fn postgres_search_ranks_ignore_forbidden_corpus_statistics() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    let actor = who(run, "rank-reader");
    publish(
        &pool,
        run,
        &stage,
        "allowed",
        "proposal_review_allowed",
        "alpha beta gamma",
        &[],
    )
    .await?;
    let rules = (0..10)
        .map(|n| PolicyRule {
            recipient: actor.clone(),
            source_name: format!("proposal_review_secret_{n}"),
            allowed: false,
        })
        .collect::<Vec<_>>();
    access::configure(&pool, run, 0, &rules).await?;
    index_all(&pool, run).await?;
    let first = search::search(&pool, &actor, &query("alpha", 100, None)).await?;
    assert_eq!(first.hits.len(), 1);
    for n in 0..10 {
        publish(
            &pool,
            run,
            &stage,
            &format!("secret-{n}"),
            &format!("proposal_review_secret_{n}"),
            &"otherword ".repeat(100),
            &[],
        )
        .await?;
    }
    index_all(&pool, run).await?;
    let after = search::search(&pool, &actor, &query("alpha", 100, None)).await?;
    assert_eq!(
        serde_json::to_value(first.hits)?,
        serde_json::to_value(after.hits)?
    );
    assert_eq!(first.total, after.total);
    assert_eq!(first.coverage, after.coverage);
    Ok(())
}

async fn wait_projected(pool: &sqlx::PgPool, run: RunId, needle: &str) -> Result<()> {
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(search::run_projector(pool.clone(), shutdown));
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let page = search::search(pool, &who(run, "reader"), &query(needle, 10, None)).await?;
            if page.total == 1 && page.coverage == "complete" {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await;
    stop.send(true)?;
    worker.await?;
    result??;
    Ok(())
}

async fn assert_unprojected(pool:&sqlx::PgPool,run:RunId)->Result<()> {
    let count:i64=sqlx::query_scalar("SELECT
        (SELECT count(*) FROM public.review_storage_search_applied WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1)
        +(SELECT count(*) FROM public.review_storage_search_segments WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1)
        +(SELECT count(*) FROM public.review_storage_search_snapshots WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1)")
        .bind(run.to_string()).fetch_one(pool).await?;
    assert_eq!(count,0,"disposable search state survived a new target");
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_restore_reprojects_previously_acknowledged_history_into_empty_target(
) -> Result<()> {
    let (pool, run, stage, admin, dir) = setup().await?;
    let admin = admin.unwrap();
    publish(
        &pool,
        run,
        &stage,
        "a",
        "proposal_review_a",
        "restoredprojectionmarker",
        &[],
    )
    .await?;
    index_all(&pool, run).await?;
    let backup=crate::pg_fixture::backup_destination(&pool).await?;
    let window=recovery::begin_backup(&pool,&backup).await?;
    recovery::complete_backup(&pool,&window).await?;
    assert!(crate::pg_fixture::repair(&pool,&backup).await?.is_empty());
    assert_unprojected(&pool,run).await?;
    wait_projected(&pool, run, "restoredprojectionmarker").await?;
    let checkpoint: i64 = sqlx::query_scalar(
        "SELECT coalesce((SELECT checkpoint FROM public.review_storage_projection_cursors_v1 WHERE database_id=current_setting('chainworks.store_id')),0)",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(checkpoint, 1);
    Ok(())
}
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_cold_recovery_reprojects_acknowledged_history_into_empty_target(
) -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    publish(
        &pool,
        run,
        &stage,
        "a",
        "proposal_review_a",
        "transferredprojectionmarker",
        &[],
    )
    .await?;
    index_all(&pool, run).await?;
    let path=_dir.path().join("cold");
    let point=recovery::cold::seal_owned(&pool,&path,None).await?;
    pool.close().await;
    crate::pg_fixture::with_recovered(&path,&point,async |cold| {
        assert_unprojected(cold,run).await?;
        wait_projected(cold,run,"transferredprojectionmarker").await?;
        let position:i64=sqlx::query_scalar(
            "SELECT checkpoint FROM public.review_storage_projection_cursors_v1
                WHERE database_id=current_setting('chainworks.store_id')").fetch_one(cold).await?;
        assert_eq!(position,1);
        Ok(())
    }).await
}

#[derive(serde::Serialize)]
struct MeasuredBudgets {
    rpo_ms: u64,
    rto_ms: u64,
    backup_pause_ms: u64,
    min_free_disk_bytes: u64,
    new_paid_services: u64,
}
fn registered_trial_budgets() -> Result<MeasuredBudgets> {
    #[derive(serde::Deserialize)]
    struct Registered {
        rpo_seconds: u64,
        rto_seconds: u64,
        backup_pause_seconds: u64,
        minimum_free_disk_bytes: u64,
        new_paid_services_allowed: bool,
    }
    let registered = if let Some(path) = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_BUDGETS") {
        serde_json::from_slice::<Registered>(&std::fs::read(path)?)?
    } else {
        Registered {
            rpo_seconds: 60,
            rto_seconds: 120,
            backup_pause_seconds: 60,
            minimum_free_disk_bytes: 10 * 1024 * 1024 * 1024,
            new_paid_services_allowed: false,
        }
    };
    anyhow::ensure!(
        registered.rpo_seconds > 0
            && registered.rto_seconds > 0
            && registered.backup_pause_seconds > 0
            && registered.minimum_free_disk_bytes > 0
            && !registered.new_paid_services_allowed,
        "operating_budget_missing"
    );
    Ok(MeasuredBudgets {
        rpo_ms: registered
            .rpo_seconds
            .checked_mul(1000)
            .ok_or_else(|| anyhow::anyhow!("operating_budget_exceeded"))?,
        rto_ms: registered
            .rto_seconds
            .checked_mul(1000)
            .ok_or_else(|| anyhow::anyhow!("operating_budget_exceeded"))?,
        backup_pause_ms: registered
            .backup_pause_seconds
            .checked_mul(1000)
            .ok_or_else(|| anyhow::anyhow!("operating_budget_exceeded"))?,
        min_free_disk_bytes: registered.minimum_free_disk_bytes,
        new_paid_services: 0,
    })
}

fn measured_free_disk_bytes(path: &std::path::Path) -> std::io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: CString and the writable output buffer remain valid throughout statvfs.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: successful statvfs initialized the structure.
    let stat = unsafe { stat.assume_init() };
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_stream_acknowledgement_never_proves_another_owners_coverage() -> Result<()> {
    let (pool,run,stage,_,_dir)=setup().await?;
    publish(
        &pool,
        run,
        &stage,
        "a",
        "proposal_review_a",
        "streamackonlymarker",
        &[],
    )
    .await?;
    let owner=db::session_store::connection::identity(&mut *pool.acquire().await?).await?;
    let other=crate::pg_fixture::registered("").await?;
    let other_id=db::session_store::connection::identity(&mut *other.acquire().await?).await?;
    assert_ne!(other_id,owner);
    sqlx::query("INSERT INTO public.review_storage_projection_events_v1 VALUES($1,1)")
        .bind(&other_id).execute(&other).await?;
    sqlx::query("INSERT INTO public.review_storage_projection_cursors_v1 VALUES($1,1)")
        .bind(&other_id).execute(&other).await?;
    assert_unprojected(&pool,run).await?;
    let page=search::search_for_verification(&pool,&who(run,"reader"),&query("streamackonlymarker",10,None)).await?;
    assert!(page.hits.is_empty());
    assert_eq!(page.coverage,"lagging");
    wait_projected(&pool,run,"streamackonlymarker").await?;
    Ok(())
}

#[tokio::test]
async fn newer_contract_and_wrong_execution_owner_refuse_cold_restore() -> Result<()> {
    let (pool,_,_,_,dir)=setup().await?;
    let path=dir.path().join("cold");
    let point=recovery::cold::seal_owned(&pool,&path,None).await?;
    crate::pg_fixture::newer_schema_refused(&path,&point).await?;
    let mut wrong=point.clone();
    wrong.owner=uuid::Uuid::new_v4();
    assert!(crate::pg_fixture::with_recovered(&path,&wrong,async |_| {
        panic!("unexpected admission")
    }).await.is_err());
    let mut unknown=serde_json::to_value(&point)?;
    unknown["unsupported_revision"]=serde_json::json!(9999);
    assert!(serde_json::from_value::<recovery::cold::RecoveryPoint>(unknown).is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_logical_manifest_and_tamper_verification() -> Result<()> {
    let (pool,run,stage,_,dir)=setup().await?;
    // Include a decision fragment and SQL-looking literal text to verify safe dump replay.
    let source_ref = domain::review_context::SourceReference {
        run_id: run,
        name: "proposal_current".into(),
        producing_generation: 1,
        source_sha256: "a".repeat(64),
    };
    let decision = domain::review_context::ReviewItemDecisionV1 {
        schema_version: 1,
        run_id: run,
        source_review_pass_id: "source-pass-1".into(),
        item_id: "item-1".into(),
        item_revision: 1,
        reviewed_proposal: source_ref.clone(),
        issuer: domain::review_context::DecisionIssuer::Reviewer {
            agent_execution_id: "reviewer-1".into(),
        },
        review_pass_id: "pass-1".into(),
        decision_id: "dec-pg-dump-1".into(),
        expected_previous_decision_id: None,
        criterion_results: vec![domain::review_context::CriterionResult {
            criterion_id: "crit-1".into(),
            status: domain::review_context::CriterionStatus::Verified,
            basis: "literal ; public.review_storage_candidates must survive".into(),
            evidence: vec![domain::review_context::EvidenceReference {
                source: source_ref,
                selector: domain::review_context::EvidenceSelector::Bytes { start: 0, end: 8 },
            }],
        }],
    };
    let decision_json = serde_json::json!({
        "review_item_decisions": [decision]
    })
    .to_string();
    publish(
        &pool,
        run,
        &stage,
        "pg-dump-item",
        "proposal_review_a",
        &decision_json,
        &[],
    )
    .await?;

    let root=dir.path().join("verified");
    let point=recovery::cold::seal_owned(&pool,&root,None).await?;
    let component=root.join(point.seal.sha256());
    let raw=std::fs::read(&component)?;
    assert_eq!(db::evidence_spool::sha256_hex(&raw), point.seal.sha256());
    std::fs::write(&component,&raw[..raw.len()-1])?;
    assert!(crate::pg_fixture::with_recovered(&root,&point,async |_| {
        panic!("damaged archive was admitted")
    }).await.is_err());
    std::fs::write(&component,&raw)?;
    crate::pg_fixture::with_recovered(&root,&point,async |cold| {
        let version=outputs::read_at(cold,run,"proposal_review_a",1).await?.unwrap();
        assert_eq!(version.content,decision_json);
        Ok(())
    }).await
}

async fn verify_session_ddl(runtime: &sqlx::PgPool, backup: &sqlx::PgPool) -> Result<()> {
    for table in [
        "session_stores",
        "session_lineages_legacy",
        "session_lineages",
        "session_generations",
        "session_events",
        "provider_sessions",
        "provider_cancellation_intents",
        "run_progress",
        "work_item_completions",
    ] {
        let select = format!("SELECT store_id FROM public.{table} LIMIT 0");
        sqlx::query(sqlx::AssertSqlSafe(select.as_str())).execute(backup).await?;
        for statement in [
            format!("INSERT INTO public.{table} (store_id) SELECT 'probe' WHERE FALSE"),
            format!("UPDATE public.{table} SET store_id = store_id WHERE FALSE"),
            format!("DELETE FROM public.{table} WHERE FALSE"),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement.as_str())).execute(runtime).await?;
            let err = sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
                .execute(backup)
                .await
                .expect_err("backup acquired a session write privilege");
            assert_eq!(err.as_database_error().and_then(|e| e.code()).as_deref(), Some("42501"));
        }
    }

    // Two copies may contain the same identifiers. A child in the second
    // store must never borrow a missing parent from the first.
    let mut tx = runtime.begin().await?;
    let first = uuid::Uuid::new_v4().to_string();
    let second = uuid::Uuid::new_v4().to_string();
    for store in [&first, &second] {
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO public.session_stores (store_id,import_sha256)
             VALUES ($1,REPEAT('a',64)) RETURNING applied_seq",
        )
        .bind(store)
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(seq, 0);
        sqlx::query(
            "INSERT INTO public.session_lineages (store_id,id,run_id,agent_id,lineage_id,session_reuse_scope,created_at)
             VALUES ($1,'lineage','run','agent','same','run','now')",
        )
        .bind(store)
        .execute(&mut *tx)
        .await?;
    }
    let counts: (i64, i64, i64, i64, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "INSERT INTO public.session_generations (store_id,id,lineage_id,generation,invocation_owner_key,
             binding_fingerprint,working_directory,workspace_mode,runtime_provider,runtime_model,status,created_at)
         VALUES ($1,'generation','lineage',4294967296,'owner','binding','directory','mode','provider','model','live','now')
         RETURNING turn_count,cumulative_prompt_tokens,cumulative_cost_cents,estimated_input_tokens,
                   latest_cached_input_tokens,latest_output_tokens,latest_model_context_window",
    )
    .bind(&first)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(counts, (0, 0, 0, 0, None, None, None));
    let event = "INSERT INTO public.session_events (store_id,id,lineage_id,generation_id,event_type,recorded_at)
                 VALUES ($1,'event','lineage','generation','started','now')";
    sqlx::query(event).bind(&first).execute(&mut *tx).await?;
    for store in [&first, &second] {
        let applied: i64 = sqlx::query_scalar(
            "INSERT INTO public.run_progress(store_id,run_id,revision,run_status,published_at)
             VALUES ($1,'run',4294967296,'running','now') RETURNING applied_revision",
        )
        .bind(store)
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(applied, 0);
        sqlx::query(
            "INSERT INTO public.work_item_completions(store_id,work_item_id,attempt_count,kind,receipt_id)
             VALUES ($1,'work',1,'advance_run','receipt')",
        )
        .bind(store)
        .execute(&mut *tx)
        .await?;
    }
    for (statement, expected) in [
        (event, "23503"),
        ("INSERT INTO public.provider_sessions (store_id,provider_session_id,run_id,provider,process_id,created_at,updated_at)
          VALUES ($1,'session','run','provider',0,'now','now')", "23514"),
        ("INSERT INTO public.provider_sessions (store_id,provider_session_id,run_id,provider,process_fate,created_at,updated_at)
          VALUES ($1,'session','run','provider','unknown','now','now')", "23514"),
        ("INSERT INTO public.provider_cancellation_intents
          (store_id,provider_session_id,cancellation_epoch,intent_state,reason,requested_at_monotonic_ms,requested_at_wall_clock)
          VALUES ($1,'session',1,'held','unknown',0,'now')", "23514"),
        ("UPDATE public.run_progress SET revision=0 WHERE store_id=$1", "23514"),
        ("UPDATE public.run_progress SET applied_revision=-1 WHERE store_id=$1", "23514"),
        ("UPDATE public.run_progress SET applied_revision=revision+1 WHERE store_id=$1", "23514"),
        ("INSERT INTO public.work_item_completions(store_id,work_item_id,attempt_count,kind,receipt_id)
          VALUES ($1,'work',1,'advance_run','different')", "23505"),
        ("INSERT INTO public.work_item_completions(store_id,work_item_id,attempt_count,kind,receipt_id)
          VALUES ($1,'work',2,'advance_run','receipt')", "23505"),
    ] {
        sqlx::query("SAVEPOINT expected_rejection").execute(&mut *tx).await?;
        let err = sqlx::query(statement).bind(&second).execute(&mut *tx).await.unwrap_err();
        assert_eq!(err.as_database_error().and_then(|e| e.code()).as_deref(), Some(expected));
        sqlx::query("ROLLBACK TO SAVEPOINT expected_rejection").execute(&mut *tx).await?;
    }
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_three_role_privilege_separation_and_backup_pool() -> Result<()> {
    use std::str::FromStr;
    let (pool, run, stage, admin, dir) = setup().await?;
    let admin = admin.unwrap();
    let dsn = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?;

    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS public.unrelated_app_secret(id INT PRIMARY KEY, secret TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS public.review_storage_test_unrelated_secret(id INT PRIMARY KEY, secret TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS public.session_unrelated_secret(id INT PRIMARY KEY, secret TEXT NOT NULL);",
    )
    .execute(&admin)
    .await?;

    storage::backend::provision_roles(&admin, None).await?;
    let report = storage::backend::verify_role_separation(&admin).await?;
    assert_eq!(report.migration_role, storage::backend::MIGRATION_ROLE);
    assert_eq!(report.runtime_role, storage::backend::RUNTIME_ROLE);
    assert_eq!(report.backup_role, storage::backend::BACKUP_ROLE);
    assert_eq!(report.verified_tables.len(), storage::backend::REVIEW_STORAGE_TABLES.len());

    let migration_pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            sqlx::postgres::PgConnectOptions::from_str(&dsn)?
                .username(storage::backend::MIGRATION_ROLE),
        )
        .await?;
    let runtime_pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            sqlx::postgres::PgConnectOptions::from_str(&dsn)?
                .username(storage::backend::RUNTIME_ROLE),
        )
        .await?;
    let backup_pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            sqlx::postgres::PgConnectOptions::from_str(&dsn)?
                .username(storage::backend::BACKUP_ROLE),
        )
        .await?;

    let test_result = async {
        storage::backend::verify_role_separation_pools(&migration_pg, &runtime_pg, &backup_pg)
            .await?;
        verify_session_ddl(&runtime_pg, &backup_pg).await?;
        for (tamper, repair) in [
            ("REVOKE DELETE ON public.session_events FROM review_storage_runtime",
             "GRANT DELETE ON public.session_events TO review_storage_runtime"),
            ("GRANT REFERENCES (store_id) ON public.session_generations TO review_storage_runtime",
             "REVOKE REFERENCES (store_id) ON public.session_generations FROM review_storage_runtime"),
            ("GRANT UPDATE (reason) ON public.provider_cancellation_intents TO review_storage_backup",
             "REVOKE UPDATE (reason) ON public.provider_cancellation_intents FROM review_storage_backup"),
            ("GRANT SELECT ON public.provider_sessions TO PUBLIC",
             "REVOKE SELECT ON public.provider_sessions FROM PUBLIC"),
            ("REVOKE UPDATE ON public.run_progress FROM review_storage_runtime",
             "GRANT UPDATE ON public.run_progress TO review_storage_runtime"),
            ("GRANT INSERT (receipt_id) ON public.work_item_completions TO review_storage_backup",
             "REVOKE INSERT (receipt_id) ON public.work_item_completions FROM review_storage_backup"),
        ] {
            sqlx::query(tamper).execute(&admin).await?;
            let rejected = storage::backend::verify_role_separation(&runtime_pg).await.is_err();
            sqlx::query(repair).execute(&admin).await?;
            assert!(rejected, "unsafe role changes passed verification");
            storage::backend::verify_role_separation(&backup_pg).await?;
        }

        // Neither runtime nor backup can read unrelated tables (both non-prefixed and prefix-colliding).
        for table in [
            "public.unrelated_app_secret",
            "public.review_storage_test_unrelated_secret",
            "public.session_unrelated_secret",
        ] {
            let query = format!("SELECT id FROM {table} LIMIT 0");
            assert!(
                sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
                    .execute(&runtime_pg)
                    .await
                    .is_err()
            );
            assert!(
                sqlx::query(sqlx::AssertSqlSafe(query.as_str()))
                    .execute(&backup_pg)
                    .await
                    .is_err()
            );
        }

        // Runtime pool writes and reads review history; dedicated backup pool captures and verifies dump.
        storage::install_backend(&pool, runtime_pg.clone()).await?;
        storage::backend::install_backup_backend(&pool, backup_pg.clone()).await?;
        publish(
            &pool,
            run,
            &stage,
            "roles-1",
            "proposal_review_a",
            "least privilege review body",
            &[],
        )
        .await?;
        let window = recovery::begin_backup(&pool, &dir.path().join("role-backup")).await?;
        let receipt = recovery::complete_backup(&pool, &window).await?;
        assert!(receipt.destination.join("execution/last_verified_backup").is_file());

        // Granting schema CREATE to runtime or INSERT to backup must be caught by verify_role_separation.
        let grant_create = format!(
            "GRANT CREATE ON SCHEMA public TO {}",
            storage::backend::RUNTIME_ROLE
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(grant_create.as_str()))
            .execute(&admin)
            .await?;
        assert!(storage::backend::verify_role_separation(&admin).await.is_err());
        let revoke_create = format!(
            "REVOKE CREATE ON SCHEMA public FROM {}",
            storage::backend::RUNTIME_ROLE
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(revoke_create.as_str()))
            .execute(&admin)
            .await?;
        storage::backend::verify_role_separation(&admin).await?;

        let grant_unrelated = format!(
            "GRANT SELECT ON TABLE public.review_storage_test_unrelated_secret TO {}",
            storage::backend::RUNTIME_ROLE
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(grant_unrelated.as_str()))
            .execute(&admin)
            .await?;
        assert!(storage::backend::verify_role_separation(&admin).await.is_err());
        let revoke_unrelated = format!(
            "REVOKE SELECT ON TABLE public.review_storage_test_unrelated_secret FROM {}",
            storage::backend::RUNTIME_ROLE
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(revoke_unrelated.as_str()))
            .execute(&admin)
            .await?;
        storage::backend::verify_role_separation(&admin).await?;

        let grant_insert = format!(
            "GRANT INSERT ON TABLE public.review_storage_candidates TO {}",
            storage::backend::BACKUP_ROLE
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(grant_insert.as_str()))
            .execute(&admin)
            .await?;
        assert!(storage::backend::verify_role_separation(&admin).await.is_err());
        Ok::<_, anyhow::Error>(())
    }
    .await;

    migration_pg.close().await;
    runtime_pg.close().await;
    backup_pg.close().await;
    let _ = sqlx::raw_sql(
        "DROP TABLE IF EXISTS public.unrelated_app_secret;
         DROP TABLE IF EXISTS public.review_storage_test_unrelated_secret;
         DROP TABLE IF EXISTS public.session_unrelated_secret;",
    )
    .execute(&admin)
    .await;
    let cleanup_roles = format!(
        "REASSIGN OWNED BY {} TO CURRENT_USER; DROP OWNED BY {}, {}, {}; DROP ROLE IF EXISTS {}, {}, {};",
        storage::backend::MIGRATION_ROLE,
        storage::backend::MIGRATION_ROLE,
        storage::backend::RUNTIME_ROLE,
        storage::backend::BACKUP_ROLE,
        storage::backend::MIGRATION_ROLE,
        storage::backend::RUNTIME_ROLE,
        storage::backend::BACKUP_ROLE,
    );
    let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(cleanup_roles.as_str()))
        .execute(&admin)
        .await;

    test_result
}

#[tokio::test]
async fn search_replayed_cursor_retains_one_corpus_and_same_continuation() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup().await?;
    for i in 0..4 {
        let name=format!("proposal_review_bounded_{i}");
        publish(&pool,run,&stage,&name,&name,"finding reusable corpus",&[]).await?;
    }
    index_all(&pool,run).await?;
    let reader=who(run,"reader");
    let first=search::search(&pool,&reader,&query("finding",1,None)).await?;
    let cursor=first.next_cursor.unwrap();
    let mut next=None;
    for _ in 0..30 {
        let page=search::search(&pool,&reader,&query("finding",1,Some(cursor.clone()))).await?;
        assert_eq!(page.total,4);
        if let Some(prior)=&next { assert_eq!(page.next_cursor.as_ref(),Some(prior),"a replay must reuse its continuation"); }
        next=page.next_cursor;
    }
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM public.review_storage_search_snapshots WHERE store_id=current_setting('chainworks.store_id')").fetch_one(&pool).await?;
    assert_eq!(count,1,"cursor replay must not duplicate frozen corpora");
    Ok(())
}

#[tokio::test]
async fn search_recipient_snapshot_budget_rejects_repeated_fresh_queries() -> Result<()> {
    let (pool,run,_,_,_dir)=setup().await?;
    let reader=who(run,"reader");
    let mut rejected=false;
    for i in 0..130 {
        match search::search(&pool,&reader,&query(&format!("distinct_{i}"),1,None)).await {
            Ok(_)=>{},
            Err(error)=> { assert_eq!(error.to_string(),"search_overloaded"); rejected=true; break; }
        }
    }
    assert!(rejected,"fresh snapshots must have a per-recipient retained-count budget");
    Ok(())
}

#[tokio::test]
async fn public_search_revision_disable_and_verification_mode_are_fail_closed() -> Result<()> {
    let (pool,run,_,_,_dir)=setup().await?;
    let reader=who(run,"reader");
    let request=query("finding",1,None);
    assert_eq!(search::search_with_admission(&pool,&reader,&request,0).await.unwrap_err().to_string(),"search_quality_proof_required");
    let backend=storage::backend_for(&pool).await?.unwrap();
    storage::install_verified_backend(&pool,backend.clone()).await?;
    assert_eq!(search::search_for_verification(&pool,&reader,&request).await.unwrap_err().to_string(),"search_quality_proof_required");
    storage::install_backend(&pool,backend).await?;
    sqlx::query("UPDATE review_storage_admission SET search_enabled=1,revision=1 WHERE singleton=1").execute(&pool).await?;
    assert!(search::search_with_admission(&pool,&reader,&request,1).await?.hits.is_empty());
    sqlx::query("UPDATE review_storage_admission SET search_enabled=0,revision=2 WHERE singleton=1").execute(&pool).await?;
    assert_eq!(search::search_with_admission(&pool,&reader,&request,1).await.unwrap_err().to_string(),"search_quality_proof_required");
    Ok(())
}

#[tokio::test]
async fn search_work_budget_rejects_large_authorized_text_before_ranking() -> Result<()> {
    let (pool,run,stage,_,_dir)=setup().await?;
    let body="finding ".repeat(1_100_000);
    publish(&pool,run,&stage,"large-search","proposal_review_large",&body,&[]).await?;
    index_all(&pool,run).await?;
    let result=search::search(&pool,&who(run,"reader"),&query("finding",1,None)).await;
    assert!(matches!(result,Err(error) if error.to_string()=="search_overloaded"),"large authorized text must respect the per-query work budget");
    Ok(())
}

#[tokio::test]
async fn fresh_search_reuses_unchanged_corpus_without_extending_expiry() -> Result<()> {
    let (pool,run,_,_,_dir)=setup().await?;
    let reader=who(run,"reader");
    let first=search::search(&pool,&reader,&query("stable",1,None)).await?;
    let (count,deadline):(i64,i64)=sqlx::query_as("SELECT COUNT(*),MAX(expires_at_ms) FROM public.review_storage_search_snapshots WHERE store_id=current_setting('chainworks.store_id')").fetch_one(&pool).await?;
    assert_eq!(count,1);
    for _ in 0..4 {
        let next=search::search(&pool,&reader,&query("stable",1,None)).await?;
        assert_eq!(next.position,first.position,"an unchanged fresh search must reuse its frozen observation");
    }
    let (count,expiry):(i64,i64)=sqlx::query_as("SELECT COUNT(*),MAX(expires_at_ms) FROM public.review_storage_search_snapshots WHERE store_id=current_setting('chainworks.store_id')").fetch_one(&pool).await?;
    assert_eq!(count,1);assert_eq!(expiry,deadline);
    Ok(())
}

#[tokio::test]
async fn search_cursor_rechecks_nonreview_dependency_identity_before_release() -> Result<()> {
    let (pool,run,stage,_,_dir)=setup().await?;
    publish(&pool,run,&stage,"basis","plain_basis","proposal dependency",&[]).await?;
    let source=domain::review_context::SourceReference{run_id:run,name:"plain_basis".into(),producing_generation:1,source_sha256:db::evidence_spool::sha256_hex(b"proposal dependency")};
    for i in 0..3 {
        let name=format!("proposal_review_dependency_{i}");
        let body=serde_json::json!({"item_id":format!("item-{i}"),"item_revision":1,"basis":source,"text":"finding dependent"}).to_string();
        publish(&pool,run,&stage,&name,&name,&body,&[]).await?;
    }
    index_all(&pool,run).await?;
    let reader=who(run,"reader");
    let first=search::search(&pool,&reader,&query("finding",1,None)).await?;
    let replacement=db::evidence_spool::sha256_hex(b"changed dependency");
    sqlx::query("INSERT INTO workflow_output_objects VALUES($1,18,$2)").bind(&replacement).bind(b"changed dependency".as_slice()).execute(&pool).await?;
    sqlx::query("UPDATE workflow_output_versions SET sha256=$1 WHERE run_id=$2 AND name='plain_basis'")
        .bind(replacement).bind(run.to_string()).execute(&pool).await?;
    let result=search::search(&pool,&reader,&query("finding",1,first.next_cursor)).await;
    assert_eq!(result.unwrap_err().to_string(),"search_snapshot_expired");
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
