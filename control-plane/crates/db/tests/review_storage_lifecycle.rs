use anyhow::Result;
use db::repos::review_source_access::Recipient;
use db::review_storage::search::{SearchIndex, SearchRequest};
use domain::ids::{IdeaId, RunId};

async fn run(pool: &sqlx::SqlitePool) -> Result<RunId> {
    let run = RunId::new();
    let idea = IdeaId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES(?,'lifecycle','test','now')")
        .bind(&idea)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES(?,?,'review_storage','review_storage','unused','unused','now')").bind(run.to_string()).bind(idea).execute(pool).await?;
    Ok(run)
}

#[tokio::test]
async fn review_storage_search_empty_native_snapshot_has_opaque_bound_cursor() -> Result<()> {
    let pool = db::pool::create_pool("sqlite::memory:").await?;
    let run = run(&pool).await?;
    let index = SearchIndex::sqlite(
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?,
    )
    .await?;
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
    let page = index.search(&pool, &recipient, &request).await?;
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
    pg: bool,
) -> Result<(
    sqlx::SqlitePool,
    RunId,
    String,
    Option<sqlx::PgPool>,
    tempfile::TempDir,
)> {
    let dir = tempfile::tempdir()?;
    let pool = db::pool::create_pool(&format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("forge.sqlite").display()
    ))
    .await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let run = run(&pool).await?;
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    let pg = if pg {
        let url = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")
            .expect("explicit isolated PostgreSQL fixture is required");
        let pg = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await?;
        storage::initialize_backend(&pg).await?;
        search::initialize_backend(&pg).await?;
        storage::install_backend(&pool, pg.clone()).await?;
        storage::set_route(&pool, run, 1, "postgresql_v1").await?;
        Some(pg)
    } else {
        None
    };
    Ok((pool, run, stage, pg, dir))
}
async fn publish(
    pool: &sqlx::SqlitePool,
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
async fn index_all(pool: &sqlx::SqlitePool, run: RunId) -> Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=? ORDER BY event_id",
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
async fn sqlite_control_native_fts_enforces_multisource_intersection_and_frozen_cursor(
) -> Result<()> {
    let (pool, run, stage, _, _dir) = setup(false).await?;
    search_policy_case(&pool, run, &stage).await
}
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_native_gin_enforces_multisource_intersection_and_frozen_cursor() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup(true).await?;
    search_policy_case(&pool, run, &stage).await
}
async fn search_policy_case(pool: &sqlx::SqlitePool, run: RunId, stage: &str) -> Result<()> {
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
    let (pool, run, stage, _, _dir) = setup(true).await?;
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
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=? ORDER BY event_id",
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
    let (pool, run, stage, pg, dir) = setup(true).await?;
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
    let window = recovery::begin_backup(&pool, &dir.path().join("backup")).await?;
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
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=? AND generation=2",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    let archived = dir.path().join("archive");
    recovery::archive_event(&pool, b, &archived).await?;
    let archive_loss_interval_ms:i64=sqlx::query_scalar("SELECT r.verified_at_ms-a.accepted_at_ms FROM review_storage_archives r JOIN review_storage_acceptances a USING(event_id) WHERE event_id=?").bind(b).fetch_one(&pool).await?;
    assert!(
        (0..=budgets.rpo_ms as i64).contains(&archive_loss_interval_ms),
        "approved RPO exceeded"
    );
    let b_id: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE event_id=?")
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
        recovery::restore_postgresql(&pool, &receipt.destination, &pg)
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
        "SELECT candidate_id FROM review_storage_acceptances WHERE run_id=? AND generation=3",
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
        "SELECT accepted_at_ms FROM review_storage_acceptances WHERE run_id=? AND generation=3",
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
    let gaps = recovery::restore_postgresql(&pool, &receipt.destination, &pg).await?;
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
        let verified_body_bytes: u64 = manifest["body_files"]
            .as_object()
            .unwrap()
            .keys()
            .map(|name| std::fs::metadata(receipt.destination.join(name)).map(|m| m.len()))
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .sum();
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
async fn postgres_transfer_preserves_snapshot_producer_receipts_policy_and_optional_absence(
) -> Result<()> {
    let (pool, run, stage, _, _dir) = setup(true).await?;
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
    let receipt = recovery::transfer(&pool, run, "sqlite_indexed_v1", "to-sqlite").await?;
    assert_eq!(receipt.backend, "sqlite_indexed_v1");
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
    let replay = recovery::transfer(&pool, run, "sqlite_indexed_v1", "to-sqlite").await?;
    assert_eq!(receipt.epoch, replay.epoch);
    assert!(recovery::transfer(&pool, run, "postgresql_v1", "to-sqlite")
        .await
        .unwrap_err()
        .to_string()
        .contains("idempotency_conflict"));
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
    let (pool, run, stage, _, _dir) = setup(true).await?;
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
    let first:String=sqlx::query_scalar("SELECT candidate_id FROM review_storage_candidates WHERE run_id=? AND idempotency_key='first'").bind(run.to_string()).fetch_one(&pool).await?;
    assert!(!storage::cleanup::mark_candidate(&pool, &first).await?);
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=?")
        .bind(&first)
        .execute(&pool)
        .await?;
    assert!(storage::cleanup::mark_candidate(&pool, &first).await?);
    storage::cleanup::finish_candidate(&pool, &first).await?;
    assert!(!storage::cleanup::mark_candidate(&pool, &first).await?);
    let stale_marks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_storage_cleanup_objects WHERE candidate_id=?",
    )
    .bind(&first)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        stale_marks, 0,
        "cleanup retry cannot strand an object tombstone"
    );
    let shared:String=sqlx::query_scalar("SELECT manifest_json FROM review_storage_candidates WHERE run_id=? AND idempotency_key='shared'").bind(run.to_string()).fetch_one(&pool).await?;
    let manifest: storage::Manifest = serde_json::from_str(&shared)?;
    let root = storage::bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    assert_eq!(
        storage::bodies::read(&root, &manifest.outputs["proposal_review_a"]).await?,
        b"same scoped bytes"
    );
    // The discarded candidate is permanently fenced; a new key rematerializes safely.
    assert!(outputs::prepare(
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
    .await
    .is_err());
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
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE run_id=?")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    assert!(!storage::cleanup::mark_candidate(&pool, &accepted).await?);
    Ok(())
}

#[tokio::test]
async fn sqlite_search_snapshot_expires_from_original_deadline() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup(false).await?;
    for name in ["proposal_review_a", "proposal_review_b"] {
        publish(&pool, run, &stage, name, name, "finding", &[]).await?;
    }
    index_all(&pool, run).await?;
    let recipient = who(run, "alice");
    let page = search::search(&pool, &recipient, &query("finding", 1, None)).await?;
    let cursor = page.next_cursor.unwrap();
    sqlx::query("UPDATE review_storage_search_snapshots SET expires_at_ms=0 WHERE token=?")
        .bind(&cursor)
        .execute(&pool)
        .await?;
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
    let (pool, run, stage, pg, _dir) = setup(true).await?;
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
    let url = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?;
    let options = sqlx::postgres::PgConnectOptions::from_str(&url)?.username(&role);
    let runtime = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let result = async {
        let denied = sqlx::query("CREATE TABLE review_storage_runtime_must_not_create(i INTEGER)")
            .execute(&runtime)
            .await;
        assert!(denied.is_err());
        let index = SearchIndex::postgresql(runtime.clone()).await?;
        let page = index
            .search(
                &pool,
                &who(run, "alice"),
                &query("leastprivilegeneedle", 10, None),
            )
            .await?;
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
    let (pool, broken, broken_stage, pg, _dir) = setup(true).await?;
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
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE run_id=?")
            .bind(broken.to_string())
            .fetch_one(&pool)
            .await?;
    sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1")
        .bind(candidate)
        .execute(&pg)
        .await?;
    let healthy = run(&pool).await?;
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'review','review','running','now')").bind(&stage).bind(healthy.to_string()).execute(&pool).await?;
    storage::set_route(&pool, healthy, 1, "postgresql_v1").await?;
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
        "SELECT checkpoint FROM review_storage_projection_state WHERE singleton=1",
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
    pool: &sqlx::SqlitePool,
    run: RunId,
    stage: &str,
    key: &str,
    base: i64,
    with_optional: bool,
) -> Result<i64> {
    let agent = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("UPDATE runs SET status='running',current_state='review' WHERE id=?")
        .bind(run.to_string())
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES(?,?,?,'reviewer','fixture','running','now')").bind(&agent).bind(stage).bind(stage).execute(pool).await?;
    let payload = serde_json::json!({"task_name":"review","agent_id":"reviewer","stage_execution_id":stage,"task_inputs":[],"task_outputs":["proposal_review_a","proposal_review_optional"],"declared_outputs":[{"output_name":"proposal_review_a","companion_output_name":"proposal_review_optional"}],"workflow_output_generation":base,"workflow_output_execution":agent,"workflow_data_plane":"forge_api_v1","p058_claimed":{"agent_execution_id":agent}});
    sqlx::query("INSERT INTO work_items(id,kind,payload_json,status,run_id,stage_id,created_at,scheduled_at) VALUES(?,'invoke_agent',?,'running',?,'review','now','now')").bind(&agent).bind(payload.to_string()).bind(run.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES(?1,?2,?2,?3,?3,'now','now')").bind(run.to_string()).bind(stage).bind(&agent).execute(pool).await?;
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
async fn postgres_transfer_checks_native_optional_absence_and_historical_approval() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup(true).await?;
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
    sqlx::query("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES(?,?,'review','requested','now')").bind(&approval).bind(run.to_string()).execute(&pool).await?;
    assert_eq!(
        publish_optional_agent(&pool, run, &stage, "second-review", 3, false).await?,
        4
    );
    assert!(outputs::read_at(&pool, run, "proposal_review_optional", 4)
        .await?
        .is_none());
    let pinned: (i64, i64) = sqlx::query_as(
        "SELECT generation,observed_generation FROM workflow_approval_versions WHERE approval_id=?",
    )
    .bind(&approval)
    .fetch_one(&pool)
    .await?;
    assert_eq!(pinned, (1, 3));
    let receipt = recovery::transfer(&pool, run, "sqlite_indexed_v1", "native-optional").await?;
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
    assert_eq!(sqlx::query_as::<_,(i64,i64)>("SELECT generation,observed_generation FROM workflow_approval_versions WHERE approval_id=?").bind(approval).fetch_one(&pool).await?,pinned);
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_current", 4)
            .await?
            .unwrap()
            .content,
        "proposal local truth"
    );
    let back = recovery::transfer(&pool, run, "postgresql_v1", "return-to-pg").await?;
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
async fn sqlite_search_ranks_ignore_forbidden_corpus_statistics() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup(false).await?;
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

async fn isolated_target(admin: &sqlx::PgPool) -> Result<(sqlx::PgPool, String)> {
    use std::str::FromStr;
    let schema = format!("review_storage_restore_{}", uuid::Uuid::new_v4().simple());
    let sql = format!("CREATE SCHEMA {schema}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(admin)
        .await?;
    let options = sqlx::postgres::PgConnectOptions::from_str(&std::env::var(
        "REVIEW_STORAGE_TEST_DATABASE_URL",
    )?)?
    .options([("search_path", schema.as_str())]);
    let target = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await?;
    storage::initialize_backend(&target).await?;
    Ok((target, schema))
}
async fn wait_projected(pool: &sqlx::SqlitePool, run: RunId, needle: &str) -> Result<()> {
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
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_restore_reprojects_previously_acknowledged_history_into_empty_target(
) -> Result<()> {
    let (pool, run, stage, admin, dir) = setup(true).await?;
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
    let backup = recovery::begin_backup(&pool, &dir.path().join("backup")).await?;
    let backup = recovery::complete_backup(&pool, &backup).await?;
    let (target, schema) = isolated_target(&admin).await?;
    storage::install_backend(&pool, target.clone()).await?;
    assert!(
        recovery::restore_postgresql(&pool, &backup.destination, &target)
            .await?
            .is_empty()
    );
    let acks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_projection_acks")
        .fetch_one(&pool)
        .await?;
    assert_eq!(acks, 0, "source-index acks cannot suppress target rebuild");
    wait_projected(&pool, run, "restoredprojectionmarker").await?;
    let checkpoint: i64 = sqlx::query_scalar(
        "SELECT checkpoint FROM review_storage_projection_state WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(checkpoint, 1);
    target.close().await;
    let sql = format!("DROP SCHEMA {schema} CASCADE");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&admin)
        .await?;
    Ok(())
}
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_transfer_reprojects_previously_acknowledged_control_into_empty_target(
) -> Result<()> {
    let (pool, run, stage, _, _dir) = setup(false).await?;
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
    let admin = sqlx::postgres::PgPoolOptions::new()
        .connect(&std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?)
        .await?;
    let (target, schema) = isolated_target(&admin).await?;
    storage::install_backend(&pool, target.clone()).await?;
    recovery::transfer(&pool, run, "postgresql_v1", "new-target").await?;
    let acks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_projection_acks")
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        acks, 0,
        "the old control index does not prove target coverage"
    );
    wait_projected(&pool, run, "transferredprojectionmarker").await?;
    target.close().await;
    let sql = format!("DROP SCHEMA {schema} CASCADE");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&admin)
        .await?;
    Ok(())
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
async fn postgres_stream_mirror_never_claims_other_backend_generation_applied() -> Result<()> {
    let (pool, run, stage, _, _dir) = setup(false).await?;
    let admin = sqlx::postgres::PgPoolOptions::new()
        .connect(&std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?)
        .await?;
    let (target, schema) = isolated_target(&admin).await?;
    storage::install_backend(&pool, target.clone()).await?;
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
    index_all(&pool, run).await?;
    let database: String =
        sqlx::query_scalar("SELECT database_id FROM review_storage_identity WHERE singleton=1")
            .fetch_one(&pool)
            .await?;
    let mirrored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_storage_projection_events_v1 WHERE database_id=$1",
    )
    .bind(&database)
    .fetch_one(&target)
    .await?;
    assert_eq!(
        mirrored, 1,
        "irrelevant events still advance the durable global stream"
    );
    let applied: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_search_applied WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&target)
            .await?;
    assert_eq!(
        applied, 0,
        "stream acknowledgment must never claim a per-run target corpus exists"
    );
    let index = SearchIndex::postgresql(target.clone()).await?;
    let page = index
        .search(
            &pool,
            &who(run, "reader"),
            &query("streamackonlymarker", 10, None),
        )
        .await?;
    assert!(page.hits.is_empty());
    assert_eq!(page.coverage, "lagging");
    target.close().await;
    let sql = format!("DROP SCHEMA {schema} CASCADE");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&admin)
        .await?;
    Ok(())
}

#[tokio::test]
async fn newer_schema_and_incompatible_runtime_guard_refuses_open_and_restore() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("future.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pool = db::pool::create_pool(&url).await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let run = run(&pool).await?;
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'review','review','running','now')")
        .bind(&stage)
        .bind(run.to_string())
        .execute(&pool)
        .await?;

    // Simulate a backup manifest produced by a newer schema/contract runtime:
    // restore_postgresql must fail closed rather than promote or apply it.
    let tampered_manifest_dir = dir.path().join("backup-newer-manifest");
    std::fs::create_dir_all(&tampered_manifest_dir)?;
    let snapshot_sqlite = tampered_manifest_dir.join("control-plane.sqlite");
    sqlx::query("VACUUM main INTO ?")
        .bind(snapshot_sqlite.to_string_lossy().as_ref())
        .execute(&pool)
        .await?;
    let sqlite_sha256 = db::evidence_spool::sha256_hex(&std::fs::read(&snapshot_sqlite)?);
    let manifest = serde_json::json!({
        "contract": "review_storage_v1",
        "backup_id": "future-backup",
        "frontier": 0,
        "sqlite_sha256": sqlite_sha256,
        "sqlite_logical_digest": "0".repeat(64),
        "sqlite_schema_version": db::migrate::binary_schema_version() as i64 + 10,
        "pg_schema_version": "unused",
        "pg_dump_sha256": "unused",
        "pg_dump_tool_version": "unused",
        "candidates": [],
        "body_files": {},
        "component_hashes": {
            "control-plane.sqlite": sqlite_sha256
        },
        "pg_version": "unused",
        "pg_wal_lsn": "unused",
        "created_at_ms": 0
    });
    std::fs::write(
        tampered_manifest_dir.join("manifest.json"),
        serde_json::to_vec(&manifest)?,
    )?;
    let dummy_pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy("postgres://postgres@127.0.0.1:1/review_storage")?;
    let restore_err = recovery::restore_postgresql(&pool, &tampered_manifest_dir, &dummy_pg)
        .await
        .unwrap_err();
    assert!(
        restore_err
            .to_string()
            .contains("incompatible_runtime_schema_version"),
        "unexpected error: {restore_err}"
    );
    dummy_pg.close().await;

    // Simulate an older runtime opening a SQLite database migrated by a newer binary.
    sqlx::query(
        "INSERT INTO _sqlx_migrations(version,description,installed_on,success,checksum,execution_time) VALUES(99999,'future_review_storage','2026-12-09 00:00:00',1,X'00',1)",
    )
    .execute(&pool)
    .await?;
    pool.close().await;
    let preflight_err = db::migrate::run_preflight(&url, None).await.unwrap_err();
    assert!(
        matches!(
            preflight_err,
            db::migrate::MigrationError::NewerThanBinary {
                applied_max: 99999,
                ..
            }
        ),
        "unexpected preflight error: {preflight_err}"
    );
    assert!(db::pool::create_pool(&url).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_pg_dump_manifest_and_tamper_verification() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let (pool, run, stage, pg, dir) = setup(true).await?;
    let pg = pg.unwrap();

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

    // Missing or incompatible pg_dump must fail closed.
    let missing_tool = dir.path().join("missing-pg_dump");
    assert!(
        recovery::resolve_pg_dump(&pg, Some(missing_tool.as_os_str()))
            .await
            .is_err()
    );
    let incompatible_tool = dir.path().join("fake-pg_dump-v12");
    std::fs::write(
        &incompatible_tool,
        "#!/bin/sh\necho 'pg_dump (PostgreSQL) 12.22'\n",
    )?;
    std::fs::set_permissions(&incompatible_tool, std::fs::Permissions::from_mode(0o700))?;
    let mismatch = recovery::resolve_pg_dump(&pg, Some(incompatible_tool.as_os_str()))
        .await
        .unwrap_err();
    assert!(
        mismatch.to_string().contains("pg_dump_version_mismatch"),
        "unexpected mismatch error: {mismatch}"
    );

    let backup_dir = dir.path().join("pg-dump-backup");
    let window = recovery::begin_backup(&pool, &backup_dir).await?;
    let receipt = recovery::complete_backup(&pool, &window).await?;
    let dump_path = receipt.destination.join("review_storage.pg_dump.sql");
    let dump_bytes = std::fs::read(&dump_path)?;
    assert!(!dump_bytes.is_empty());
    let dump_text = String::from_utf8_lossy(&dump_bytes);
    assert!(dump_text.contains("review_storage_candidates"));
    assert!(dump_text.contains("review_storage_outputs"));
    assert!(dump_text.contains("review_storage_decisions"));
    assert!(!dump_text.contains("PGPASSWORD"));

    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(receipt.destination.join("manifest.json"))?)?;
    let expected_dump_sha = db::evidence_spool::sha256_hex(&dump_bytes);
    assert_eq!(manifest["pg_dump_sha256"].as_str(), Some(expected_dump_sha.as_str()));
    assert_ne!(manifest["pg_dump_tool_version"].as_str(), Some("unused"));
    assert_eq!(
        manifest["sqlite_schema_version"].as_i64(),
        Some(db::migrate::binary_schema_version() as i64)
    );
    assert_eq!(
        manifest["pg_schema_version"].as_str(),
        Some(recovery::PG_SCHEMA_VERSION)
    );
    assert_eq!(manifest["frontier"].as_i64(), Some(1));
    assert_eq!(
        manifest["component_hashes"]["review_storage.pg_dump.sql"].as_str(),
        Some(expected_dump_sha.as_str())
    );

    // Tampering with review_storage.pg_dump.sql must fail verification during restore.
    let mut tampered = dump_bytes.clone();
    tampered.extend_from_slice(b"\n-- tampered\n");
    std::fs::write(&dump_path, &tampered)?;
    assert!(recovery::restore_postgresql(&pool, &receipt.destination, &pg).await.is_err());

    // Restore original dump and verify clean isolated restore succeeds.
    std::fs::write(&dump_path, &dump_bytes)?;
    let (target, schema) = isolated_target(&pg).await?;
    let restore_res = recovery::restore_postgresql(&pool, &receipt.destination, &target).await;
    target.close().await;
    let cleanup_sql = format!("DROP SCHEMA {schema} CASCADE");
    sqlx::raw_sql(sqlx::AssertSqlSafe(cleanup_sql.as_str()))
        .execute(&pg)
        .await?;
    assert!(restore_res?.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn postgres_three_role_privilege_separation_and_backup_pool() -> Result<()> {
    use std::str::FromStr;
    let (pool, run, stage, admin, dir) = setup(true).await?;
    let admin = admin.unwrap();
    let dsn = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?;

    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS public.unrelated_app_secret(id INT PRIMARY KEY, secret TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS public.review_storage_test_unrelated_secret(id INT PRIMARY KEY, secret TEXT NOT NULL);",
    )
    .execute(&admin)
    .await?;

    storage::backend::provision_roles(&admin, None).await?;
    let report = storage::backend::verify_role_separation(&admin).await?;
    assert_eq!(report.migration_role, storage::backend::MIGRATION_ROLE);
    assert_eq!(report.runtime_role, storage::backend::RUNTIME_ROLE);
    assert_eq!(report.backup_role, storage::backend::BACKUP_ROLE);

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

        // Neither runtime nor backup can read unrelated tables (both non-prefixed and prefix-colliding).
        for table in [
            "public.unrelated_app_secret",
            "public.review_storage_test_unrelated_secret",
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
        assert!(receipt.destination.join("review_storage.pg_dump.sql").exists());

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
         DROP TABLE IF EXISTS public.review_storage_test_unrelated_secret;",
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
