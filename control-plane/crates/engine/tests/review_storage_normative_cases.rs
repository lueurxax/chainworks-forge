//! Normative P115 case verification against real Rust modules.
//! Maps every `case_id` in `docs/evidence/rollout-contract/review-storage/failure-cases.fixture.json`
//! and `docs/evidence/rollout-contract/review-storage/operator-readback.fixture.json`
//! to the authoritative `db`, `engine`, `acp`, and `domain` implementations.

use anyhow::{Context, Result};
use chrono::Utc;
use db::{
    repos::{
        review_source_access::{self as access, PolicyRule, Recipient, SourceProvenance},
        rollout_contract_checks::{
            RolloutContractDecision, RolloutContractStatus, StoredRolloutContractCheck,
        },
        workflow_outputs::{self as outputs, CommitOutputs},
    },
    review_storage::{
        self as storage, bodies, candidates, cleanup, recovery, search, StorageError,
        POSTGRES_BACKEND, SQLITE_BACKEND,
    },
    write_class::WriteLane,
    writer::{
        begin_registered_immediate_transaction, class_a_operation, register_shared_writer, DbWriter,
    },
};
use domain::{
    artifact::{Artifact, ArtifactFormat},
    ids::{ArtifactId, IdeaId, RunId, StageExecutionId},
    review_context::SourceReference,
    run::{Run, RunStatus},
};
use engine::{
    review_storage_activation::{
        self as activation, ActivationError, AdmissionTarget, OperatingBudgets,
    },
    rollout_contract_preflight::{
        implementation_run_start_rollout_contract_preflight, review_storage_readback_camel_key,
        rollout_contract_readback_for_lane, RolloutContractPreflightAction,
        REVIEW_STORAGE_READBACK_FIELDS,
    },
};
use serde_json::Value;
use sqlx::{PgPool, SqlitePool};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};
use tempfile::TempDir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("repo root")
        .to_path_buf()
}

async fn setup_sqlite_at(url: &str) -> Result<(SqlitePool, RunId, String)> {
    let pool = db::pool::create_pool(url).await?;
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
    let run = RunId::new();
    let idea = IdeaId::new().to_string();
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES (?,'normative','test','now')")
        .bind(&idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES (?,?,'running','wf','wf','unused','unused','now','review')")
        .bind(run.to_string())
        .bind(idea)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,'review','review','running','now')")
        .bind(&stage)
        .bind(run.to_string())
        .execute(&pool)
        .await?;
    Ok((pool, run, stage))
}

async fn setup_sqlite() -> Result<(SqlitePool, RunId, String)> {
    setup_sqlite_at("sqlite::memory:").await
}

async fn setup_postgres() -> Result<(TempDir, SqlitePool, RunId, String, PgPool)> {
    let dir = TempDir::new()?;
    let db_path = dir.path().join("forge.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let (pool, run, stage) = setup_sqlite_at(&url).await?;
    let dsn = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")
        .context("REVIEW_STORAGE_TEST_DATABASE_URL is required for PostgreSQL normative cases")?;
    let pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect(&dsn)
        .await?;
    storage::initialize_backend(&pg).await?;
    storage::install_backend(&pool, pg.clone()).await?;
    storage::set_route(&pool, run, 1, POSTGRES_BACKEND).await?;
    Ok((dir, pool, run, stage, pg))
}

fn commit_req<'a>(
    run_id: RunId,
    stage_execution_id: &'a str,
    idempotency_key: &'a str,
    expected_generation: i64,
    inputs: &'a [String],
    outputs: &'a BTreeMap<String, String>,
) -> CommitOutputs<'a> {
    CommitOutputs {
        run_id,
        stage_execution_id,
        agent_execution_id: None,
        expected_generation,
        idempotency_key,
        inputs,
        outputs,
    }
}

fn test_run(workspace_root: &std::path::Path) -> Run {
    Run {
        id: RunId::new(),
        idea_id: IdeaId::new(),
        status: RunStatus::Running,
        workflow_id: "proposal-implementation".to_string(),
        workflow_title: "Proposal implementation".to_string(),
        workspace_root: workspace_root.to_string_lossy().to_string(),
        artifact_root: workspace_root
            .join(".chainworks")
            .to_string_lossy()
            .to_string(),
        started_at: Utc::now(),
        completed_at: None,
        cancellation_requested_at: None,
        cancellation_settled_at: None,
        cancellation_settlement_log: None,
        current_state: Some("state_7_implementation_started".to_string()),
        workflow_yaml_path: None,
        agent_catalog_yaml_path: None,
        worktree_root: None,
        base_branch: None,
        base_revision: None,
        target_branch: None,
        delivery_configuration_json: None,
        delivery_preflight_json: Some(
            serde_json::json!({
                "rollout_contract_preflight": {
                    "enforcement_mode": {
                        "authorized": true,
                        "principal_id": "operator:test",
                        "audit_event_id": RunId::new().to_string(),
                        "reason_code": "p115_test_policy",
                        "expires_at": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
                        "mode": "enforce",
                    }
                }
            })
            .to_string(),
        ),
        workflow_family: None,
        project_key: None,
        risk_class: None,
        stack: None,
        workflow_snapshot_hash: None,
        catalog_snapshot_hash: None,
        workflow_snapshot_json: None,
        catalog_snapshot_json: None,
        drift_detected_at: None,
        drift_details_json: None,
        chainworks_meta_root: None,
        review_routing_json: None,
        closeout_readiness_mode: None,
    }
}

fn test_artifact(run: &Run, relative_or_abs_path: &std::path::Path) -> Artifact {
    let file_path = relative_or_abs_path
        .strip_prefix(&run.workspace_root)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| relative_or_abs_path.to_string_lossy().to_string());
    Artifact {
        id: ArtifactId::new(),
        run_id: run.id,
        stage_id: "approved".to_string(),
        agent_id: "proposal".to_string(),
        name: "approved_proposal".to_string(),
        contract_id: "approved_proposal".to_string(),
        format: ArtifactFormat::Json,
        file_path,
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".to_string(),
        model: None,
        created_at: Utc::now(),
        is_pinned: true,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    }
}

async fn approved_readback_check(
    pool: &SqlitePool,
    run_id: RunId,
) -> Result<(TempDir, StoredRolloutContractCheck)> {
    let dir = TempDir::new()?;
    let mut run = test_run(dir.path());
    run.id = run_id;
    for relative in [
        "docs/evidence/rollout-contract/review-storage/rollout-contract.json",
        "docs/evidence/rollout-contract/review-storage/operator-readback.fixture.json",
        "docs/evidence/rollout-contract/review-storage/failure-cases.fixture.json",
    ] {
        let destination = dir.path().join(relative);
        std::fs::create_dir_all(destination.parent().context("fixture parent")?)?;
        std::fs::copy(repo_root().join(relative), destination)?;
    }
    let proposal = dir.path().join("approved.json");
    std::fs::write(
        &proposal,
        serde_json::to_vec(&serde_json::json!({
            "proposal_id": "review-storage",
            "proposal_revision_id": "normative-runtime-readback",
            "rollout_contract_sidecar": "docs/evidence/rollout-contract/review-storage/rollout-contract.json"
        }))?,
    )?;
    let evaluation = implementation_run_start_rollout_contract_preflight(
        pool,
        &run,
        Some(&test_artifact(&run, &proposal)),
    )
    .await?;
    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Pass);
    assert_eq!(evaluation.check.decision, RolloutContractDecision::Release);
    Ok((dir, evaluation.check))
}

fn readback_snake_key(key: &str) -> String {
    let mut snake = String::new();
    for character in key.chars() {
        if character.is_ascii_uppercase() {
            snake.push('_');
            snake.push(character.to_ascii_lowercase());
        } else {
            snake.push(character);
        }
    }
    snake
}

fn normalized_readback(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (readback_snake_key(key), normalized_readback(value)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(normalized_readback).collect()),
        other => other.clone(),
    }
}

/// A dropped field, stale operational value, divergent reason, or wrong GraphQL
/// mapping must fail even when the other three lanes still report correctly.
async fn assert_four_lane_readback(
    pool: &SqlitePool,
    run_id: RunId,
    check: &StoredRolloutContractCheck,
    expected: Value,
) -> Result<Value> {
    let fixture: Value = serde_json::from_slice(&std::fs::read(
        repo_root()
            .join("docs/evidence/rollout-contract/review-storage/operator-readback.fixture.json"),
    )?)?;
    let mut baseline = None;
    for lane in ["run_report", "mcp", "release_receipt", "graphql"] {
        let actual = rollout_contract_readback_for_lane(pool, run_id, check, lane).await?;
        for field in fixture["parity_lanes"][lane]
            .as_object()
            .context("lane fixture")?
            .keys()
        {
            let normalized_field = readback_snake_key(field);
            if check.proposal_id != "review-storage"
                && REVIEW_STORAGE_READBACK_FIELDS.contains(&normalized_field.as_str())
            {
                continue; // A missing artifact has no proposal identity yet.
            }
            assert!(
                actual.get(field).is_some(),
                "{lane} missing fixture field {field}"
            );
        }
        let mut normalized = normalized_readback(&actual);
        assert_eq!(normalized["source_lane"], lane);
        for (field, expected_value) in expected.as_object().context("expected fields")? {
            assert_eq!(normalized[field], *expected_value, "{lane}: {field}");
        }
        normalized
            .as_object_mut()
            .context("readback object")?
            .remove("source_lane");
        if let Some(first) = &baseline {
            assert_eq!(&normalized, first, "semantic readback mismatch in {lane}");
        } else {
            baseline = Some(normalized);
        }
    }
    baseline.context("four readback lanes")
}

#[tokio::test]
async fn case_zero_hit_lagging_search_has_four_lane_readback() -> Result<()> {
    let (pool, run, stage) = setup_sqlite().await?;
    let (_workspace, check) = approved_readback_check(&pool, run).await?;
    let values = BTreeMap::from([("proposal_review_a".into(), "not-yet-projected".into())]);
    outputs::commit(&pool, &commit_req(run, &stage, "lagging", 0, &[], &values)).await?;
    let receipt = candidates::accepted_receipt(&pool, run, "lagging")
        .await?
        .context("receipt")?;
    let recipient = Recipient::Principal {
        run_id: run,
        principal_id: "reader".into(),
    };
    let page = search::search(
        &pool,
        &recipient,
        &search::SearchRequest {
            query: "not-yet-projected".into(),
            language: "en".into(),
            review_pass_id: None,
            limit: 10,
            cursor: None,
        },
    )
    .await?;
    assert_eq!(page.coverage, "lagging");
    assert!(page.hits.is_empty());
    assert!(
        page.next_cursor.is_none(),
        "metadata must not invent another page"
    );
    assert!(!page.position.is_empty());
    assert!(
        page.position.parse::<i64>().is_err(),
        "public position must be opaque"
    );
    let readback = assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            "status": "pass", "backend_decision": "release", "failure_reasons": [],
            "hold_conditions": [], "storage_backend": "sqlite_indexed_v1", "route_epoch": 1,
            "route_admission_state": "open", "accepted_run_generation": 1,
            "accepted_receipt_id": receipt["candidate_id"],
            "search_coverage": "lagging", "search_position": page.position,
            "search_policy_revision": null, "recovery_gap": null,
            "new_postgresql_admission_enabled": false, "history_search_admission_enabled": false,
            "native_behavioral_gate_status": "not_run", "placement_trial_status": "not_run"
        }),
    )
    .await?;
    let expires = chrono::DateTime::parse_from_rfc3339(
        readback["search_snapshot_expires_at"]
            .as_str()
            .context("snapshot expiry")?,
    )?
    .timestamp_millis();
    let now = Utc::now().timestamp_millis();
    assert!(
        expires > now && expires <= now + 600_000,
        "snapshot must have a bounded TTL"
    );
    sqlx::query("UPDATE review_storage_search_snapshots SET expires_at_ms=0")
        .execute(&pool)
        .await?;
    assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            "search_coverage": null, "search_position": null, "search_snapshot_expires_at": null
        }),
    )
    .await?;
    Ok(())
}

#[test]
fn normative_fixture_inventory_covers_all_cases() -> Result<()> {
    let fixture_path = repo_root()
        .join("docs/evidence/rollout-contract/review-storage/failure-cases.fixture.json");
    let fixture: Value = serde_json::from_slice(&std::fs::read(fixture_path)?)?;
    let actual_ids: BTreeSet<String> = fixture["cases"]
        .as_array()
        .context("missing cases array")?
        .iter()
        .map(|c| {
            c["case_id"]
                .as_str()
                .context("missing case_id")
                .map(str::to_owned)
        })
        .collect::<Result<_>>()?;
    let expected_ids: BTreeSet<String> = [
        "complete-pass-sibling-and-settlement-crash",
        "same-destination-one-winner",
        "accepted-replay-before-postgresql",
        "repair-outage-does-not-hold-writer",
        "typed-exact-read-results",
        "mixed-source-revoke-before-observation",
        "backup-pause-interruption-and-verification",
        "restore-known-suffix-or-hold-gap",
        "route-transfer-fences-old-candidate",
        "route-policy-or-runtime-mismatch",
        "placement-primary-interval-controls-decision",
        "admission-requires-all-proof-and-budgets",
        "operating-budget-missing",
        "missing-declaration-holds-scheduling",
        "static-pass-does-not-enable-storage",
        "out-of-order-projector-checkpoint",
        "daemon-only-keychain-roles-and-process-canary",
        "disable-new-admission-preserves-existing-route",
        "expired-lease-and-binary-scope-cleanup",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(actual_ids, expected_ids);
    Ok(())
}

/// Case: complete-pass-sibling-and-settlement-crash
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_complete_pass_sibling_and_settlement_crash() -> Result<()> {
    let (_dir, pool, run, stage, _pg) = setup_postgres().await?;
    let prior = BTreeMap::from([("proposal_review_a".into(), "prior-gen".into())]);
    let g1 = outputs::commit(&pool, &commit_req(run, &stage, "prior", 0, &[], &prior)).await?;
    assert_eq!(g1, 1);

    // Prepare main pass (3 sources) and an unrelated sibling from the same base.
    let sibling = BTreeMap::from([("proposal_review_sibling".into(), "sibling-ok".into())]);
    let sibling_gen = outputs::commit(
        &pool,
        &commit_req(run, &stage, "sibling", g1, &[], &sibling),
    )
    .await?;
    assert_eq!(sibling_gen, 2);

    let pass = BTreeMap::from([
        ("proposal_review_a".into(), "pass-source-1".into()),
        ("proposal_review_b".into(), "pass-source-2".into()),
        ("proposal_review_c".into(), "pass-source-3".into()),
    ]);
    let req = commit_req(run, &stage, "complete-pass", g1, &[], &pass);
    let prepared = outputs::prepare(&pool, &req).await?;

    // Simulate interruption before SQLite settlement commit: rollback the tx.
    {
        let op = class_a_operation(
            "workflow_outputs.commit",
            WriteLane::CriticalBarrier,
            "interrupt-before-commit",
        );
        let mut tx = begin_registered_immediate_transaction(&pool, op, "test").await?;
        let _ = outputs::commit_prepared_tx(&mut tx, &prepared).await?;
        tx.rollback().await?;
    }
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_a", 2)
            .await?
            .context("prior generation must remain visible after crash")?
            .content,
        "prior-gen"
    );
    assert!(outputs::read_at(&pool, run, "proposal_review_b", 2)
        .await?
        .is_none());

    // Resume same delivery: succeeds as public generation 3, preserving sibling at 2.
    let resumed_gen = outputs::commit(&pool, &req).await?;
    assert_eq!(resumed_gen, 3);
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_sibling", 3)
            .await?
            .context("sibling preserved")?
            .generation,
        2
    );
    let acceptances: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=? AND generation=?",
    )
    .bind(run.to_string())
    .bind(resumed_gen)
    .fetch_one(&pool)
    .await?;
    assert_eq!(acceptances, 1);
    Ok(())
}

/// Case: same-destination-one-winner
#[tokio::test]
async fn case_same_destination_one_winner() -> Result<()> {
    let (pool, run, stage) = setup_sqlite().await?;
    let a = BTreeMap::from([("proposal_review_a".into(), "winner bytes".into())]);
    let b = BTreeMap::from([("proposal_review_a".into(), "loser bytes".into())]);
    let req_a = commit_req(run, &stage, "cand-a", 0, &[], &a);
    let req_b = commit_req(run, &stage, "cand-b", 0, &[], &b);
    let pa = outputs::prepare(&pool, &req_a).await?;
    let pb = outputs::prepare(&pool, &req_b).await?;

    let op1 = class_a_operation(
        "workflow_outputs.commit",
        WriteLane::CriticalBarrier,
        "cand-a",
    );
    let mut tx1 = begin_registered_immediate_transaction(&pool, op1, "test").await?;
    let g1 = outputs::commit_prepared_tx(&mut tx1, &pa).await?;
    tx1.commit().await?;
    assert_eq!(g1, 1);

    let op2 = class_a_operation(
        "workflow_outputs.commit",
        WriteLane::CriticalBarrier,
        "cand-b",
    );
    let mut tx2 = begin_registered_immediate_transaction(&pool, op2, "test").await?;
    assert!(outputs::commit_prepared_tx(&mut tx2, &pb).await.is_err());
    tx2.rollback().await?;

    assert_eq!(outputs::current_generation(&pool, run).await?, 1);
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_a", 1)
            .await?
            .context("winner intact")?
            .content,
        "winner bytes"
    );
    Ok(())
}

/// Case: accepted-replay-before-postgresql
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_accepted_replay_before_postgresql() -> Result<()> {
    let (dir, pool, run, stage, pg) = setup_postgres().await?;
    let db_url = format!("sqlite://{}", dir.path().join("forge.sqlite").display());
    let first = BTreeMap::from([("proposal_review_a".into(), "accepted-body".into())]);
    let req = commit_req(run, &stage, "fixture-op-1", 0, &[], &first);
    let gen = outputs::commit(&pool, &req).await?;
    assert_eq!(gen, 1);
    let receipt = candidates::accepted_receipt(&pool, run, "fixture-op-1")
        .await?
        .context("receipt missing")?;

    // Advance head and mark stage terminal.
    let later = BTreeMap::from([("idea_brief".into(), "later".into())]);
    assert_eq!(
        outputs::commit(&pool, &commit_req(run, &stage, "later-op", 1, &[], &later)).await?,
        2
    );
    sqlx::query("UPDATE stage_executions SET status='completed' WHERE id=?")
        .bind(&stage)
        .execute(&pool)
        .await?;

    // Close PostgreSQL and reopen SQLite (restart without PG).
    pg.close().await;
    pool.close().await;
    let reopened = db::pool::create_pool(&db_url).await?;
    register_shared_writer(&reopened, Arc::new(DbWriter::new(reopened.clone()))).await?;

    assert_eq!(outputs::commit(&reopened, &req).await?, gen);
    assert_eq!(
        candidates::accepted_receipt(&reopened, run, "fixture-op-1")
            .await?
            .context("reopened receipt")?,
        receipt
    );
    let changed = BTreeMap::from([("proposal_review_a".into(), "tampered-body".into())]);
    let err = outputs::commit(
        &reopened,
        &commit_req(run, &stage, "fixture-op-1", 0, &[], &changed),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err.downcast_ref::<outputs::OutputError>(),
        Some(outputs::OutputError::IdempotencyConflict)
    ));
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_acceptances WHERE run_id=?")
            .bind(run.to_string())
            .fetch_one(&reopened)
            .await?;
    assert_eq!(count, 2);
    let replay_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_storage_acceptances a JOIN review_storage_candidates c USING(candidate_id) WHERE a.run_id=? AND c.idempotency_key='fixture-op-1'",
    )
    .bind(run.to_string())
    .fetch_one(&reopened)
    .await?;
    assert_eq!(replay_count, 1);
    Ok(())
}

/// Case: repair-outage-does-not-hold-writer
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_repair_outage_does_not_hold_writer() -> Result<()> {
    let (_dir, pool, run, stage, pg) = setup_postgres().await?;
    let body = "x".repeat(1024);
    let expected_sha = db::evidence_spool::sha256_hex(body.as_bytes());
    let values = BTreeMap::from([("proposal_review_a".into(), body.clone())]);
    let gen = outputs::commit(&pool, &commit_req(run, &stage, "op-pg", 0, &[], &values)).await?;
    assert_eq!(gen, 1);

    // Take PostgreSQL down.
    pg.close().await;
    let err = outputs::read_at(&pool, run, "proposal_review_a", gen)
        .await
        .unwrap_err();
    let storage_err = err
        .downcast_ref::<StorageError>()
        .context("expected typed StorageError::Unavailable")?;
    assert!(matches!(storage_err, StorageError::Unavailable));
    assert!(storage_err.retryable());

    // Local metadata (length, sha256) remains preserved in SQLite.
    let meta: (i64, String) = sqlx::query_as(
        "SELECT o.size_bytes, o.sha256 FROM workflow_output_versions v JOIN workflow_output_objects o ON o.sha256=v.sha256 WHERE v.run_id=? AND v.generation=? AND v.name='proposal_review_a'",
    )
    .bind(run.to_string())
    .bind(gen)
    .fetch_one(&pool)
    .await?;
    assert_eq!(meta, (1024, expected_sha));

    // A second SQLite-routed run still publishes cleanly without being blocked.
    let run2 = RunId::new();
    let idea2 = IdeaId::new().to_string();
    let stage2 = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES (?,'sqlite-run','test','now')")
        .bind(&idea2)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES (?,?,'running','wf','wf','unused','unused','now','review')")
        .bind(run2.to_string())
        .bind(idea2)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES (?,?,'review','review','running','now')")
        .bind(&stage2)
        .bind(run2.to_string())
        .execute(&pool)
        .await?;
    assert_eq!(storage::route(&pool, run2).await?.backend, SQLITE_BACKEND);
    let sqlite_vals = BTreeMap::from([("proposal_review_a".into(), "sqlite ok".into())]);
    assert_eq!(
        outputs::commit(
            &pool,
            &commit_req(run2, &stage2, "op-sqlite", 0, &[], &sqlite_vals)
        )
        .await?,
        1
    );

    // Restore PostgreSQL and verify exact read succeeds.
    let dsn = std::env::var("REVIEW_STORAGE_TEST_DATABASE_URL")?;
    let pg2 = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&dsn)
        .await?;
    storage::install_backend(&pool, pg2).await?;
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_a", gen)
            .await?
            .context("restored read")?
            .content,
        body
    );
    Ok(())
}

/// Case: typed-exact-read-results
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_typed_exact_read_results() -> Result<()> {
    let (_dir, pool, run, stage, pg) = setup_postgres().await?;
    let values = BTreeMap::from([("proposal_review_a".into(), "immutable-exact".into())]);
    let gen = outputs::commit(&pool, &commit_req(run, &stage, "exact-op", 0, &[], &values)).await?;
    let sha = db::evidence_spool::sha256_hex(b"immutable-exact");

    // Denied vs absent authorization probe yield identical unauthorized outcome.
    let alice = Recipient::Principal {
        run_id: run,
        principal_id: "alice".into(),
    };
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: alice.clone(),
            source_name: "proposal_review_a".into(),
            allowed: false,
        }],
    )
    .await?;
    let denied_auth = access::authorize_sources(
        &pool,
        &alice,
        &[SourceProvenance::WorkflowOutput {
            source: SourceReference {
                run_id: run,
                name: "proposal_review_a".into(),
                producing_generation: gen,
                source_sha256: sha.clone(),
            },
        }],
    )
    .await;
    let absent_auth = access::authorize_sources(
        &pool,
        &alice,
        &[SourceProvenance::WorkflowOutput {
            source: SourceReference {
                run_id: run,
                name: "proposal_review_absent".into(),
                producing_generation: 99,
                source_sha256: sha,
            },
        }],
    )
    .await;
    assert!(denied_auth.is_err() && absent_auth.is_err());

    // Integrity mismatch (corrupted PG bytes).
    let candidate_id: String =
        sqlx::query_scalar("SELECT candidate_id FROM review_storage_acceptances WHERE run_id=?")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    sqlx::query("UPDATE review_storage_outputs SET body=$1 WHERE candidate_id=$2 AND name='proposal_review_a'")
        .bind(b"corrupted".as_slice())
        .bind(&candidate_id)
        .execute(&pg)
        .await?;
    let integrity_err = outputs::read_at(&pool, run, "proposal_review_a", gen)
        .await
        .unwrap_err();
    let e1 = integrity_err
        .downcast_ref::<StorageError>()
        .context("StorageError::Integrity")?;
    assert_eq!(e1.code(), "integrity_mismatch");
    assert!(!e1.retryable());

    // Missing accepted data (deleted PG row).
    sqlx::query("DELETE FROM review_storage_outputs WHERE candidate_id=$1")
        .bind(&candidate_id)
        .execute(&pg)
        .await?;
    let missing_err = outputs::read_at(&pool, run, "proposal_review_a", gen)
        .await
        .unwrap_err();
    let e2 = missing_err
        .downcast_ref::<StorageError>()
        .context("StorageError::Missing")?;
    assert_eq!(e2.code(), "accepted_data_missing");
    assert!(!e2.retryable());

    // Unavailable (closed pool).
    pg.close().await;
    let unavail_err = outputs::read_at(&pool, run, "proposal_review_a", gen)
        .await
        .unwrap_err();
    let e3 = unavail_err
        .downcast_ref::<StorageError>()
        .context("StorageError::Unavailable")?;
    assert_eq!(e3.code(), "storage_unavailable");
    assert!(e3.retryable());
    Ok(())
}

/// Case: mixed-source-revoke-before-observation
#[tokio::test]
async fn case_mixed_source_revoke_before_observation() -> Result<()> {
    let (pool, run, stage) = setup_sqlite().await?;
    let (_workspace, check) = approved_readback_check(&pool, run).await?;
    let caller_a = Recipient::Principal {
        run_id: run,
        principal_id: "caller-a".into(),
    };
    let caller_b = Recipient::Principal {
        run_id: run,
        principal_id: "caller-b".into(),
    };

    for (key, name, body, inputs) in [
        (
            "pub",
            "proposal_review_public",
            "public-only-term shared",
            vec![],
        ),
        (
            "sec",
            "proposal_review_restricted",
            "restricted-only-term secretbytes",
            vec![],
        ),
        (
            "mix",
            "score_lift_backlog",
            "restricted-only-term merged segment",
            vec![
                "proposal_review_public".to_owned(),
                "proposal_review_restricted".to_owned(),
            ],
        ),
    ] {
        let gen = outputs::current_generation(&pool, run).await?;
        let vals = BTreeMap::from([(name.into(), body.into())]);
        outputs::commit(&pool, &commit_req(run, &stage, key, gen, &inputs, &vals)).await?;
    }
    let event_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=? ORDER BY event_id",
    )
    .bind(run.to_string())
    .fetch_all(&pool)
    .await?;
    for eid in event_ids {
        search::project_event(&pool, eid).await?;
    }

    // Warm cursor before revocation for caller-a.
    let before = search::search(
        &pool,
        &caller_a,
        &search::SearchRequest {
            query: "restricted-only-term".into(),
            language: "en".into(),
            review_pass_id: None,
            limit: 1,
            cursor: None,
        },
    )
    .await?;
    assert_eq!(before.total, 2);
    let stale_cursor = before.next_cursor.clone();
    assert!(stale_cursor.is_some());
    assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            "search_coverage": "complete", "search_position": before.position,
            "search_policy_revision": null, "accepted_run_generation": 3
        }),
    )
    .await?;

    // Revoke restricted source for caller-a.
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: caller_a.clone(),
            source_name: "proposal_review_restricted".into(),
            allowed: false,
        }],
    )
    .await?;

    // A changed source policy invalidates operator snapshot metadata as well as
    // cursor reads; no lane may label an old-policy snapshot as current.
    assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            "search_coverage": null, "search_position": null,
            "search_snapshot_expires_at": null, "search_policy_revision": 1,
            "new_postgresql_admission_enabled": false, "history_search_admission_enabled": false
        }),
    )
    .await?;

    // Old cursor bound to old policy must fail with search_snapshot_expired.
    let expired_err = search::search(
        &pool,
        &caller_a,
        &search::SearchRequest {
            query: "restricted-only-term".into(),
            language: "en".into(),
            review_pass_id: None,
            limit: 1,
            cursor: stale_cursor,
        },
    )
    .await
    .unwrap_err();
    assert!(expired_err.to_string().contains("search_snapshot_expired"));

    // caller-a observations for restricted-only-term and absent-only-term match identically.
    let denied = search::search(
        &pool,
        &caller_a,
        &search::SearchRequest {
            query: "restricted-only-term".into(),
            language: "en".into(),
            review_pass_id: None,
            limit: 10,
            cursor: None,
        },
    )
    .await?;
    let absent = search::search(
        &pool,
        &caller_a,
        &search::SearchRequest {
            query: "absent-only-term".into(),
            language: "en".into(),
            review_pass_id: None,
            limit: 10,
            cursor: None,
        },
    )
    .await?;
    assert_eq!(denied.hits.len(), 0);
    assert_eq!(
        (
            denied.total,
            denied.hits.len(),
            &denied.coverage,
            &denied.next_cursor
        ),
        (
            absent.total,
            absent.hits.len(),
            &absent.coverage,
            &absent.next_cursor
        )
    );
    assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            "search_coverage": "complete", "search_position": absent.position,
            "search_policy_revision": 1, "accepted_run_generation": 3
        }),
    )
    .await?;

    // caller-b still sees both segments and resolves exact bytes.
    let allowed = search::search(
        &pool,
        &caller_b,
        &search::SearchRequest {
            query: "restricted-only-term".into(),
            language: "en".into(),
            review_pass_id: None,
            limit: 10,
            cursor: None,
        },
    )
    .await?;
    assert_eq!(allowed.total, 2);
    Ok(())
}

/// Case: backup-pause-interruption-and-verification
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_backup_pause_interruption_and_verification() -> Result<()> {
    let (dir, pool, run, stage, _pg) = setup_postgres().await?;
    let vals = BTreeMap::from([("proposal_review_a".into(), "backup-body".into())]);
    outputs::commit(&pool, &commit_req(run, &stage, "bk-1", 0, &[], &vals)).await?;

    let first = recovery::begin_backup(&pool, &dir.path().join("backup-1")).await?;
    let first_receipt = recovery::complete_backup(&pool, &first).await?;

    // Second capture starts backup_freezing barrier -> preparations & route transfers blocked.
    let second = recovery::begin_backup(&pool, &dir.path().join("backup-2")).await?;
    let next_vals = BTreeMap::from([("proposal_review_b".into(), "during-barrier".into())]);
    assert!(
        outputs::prepare(&pool, &commit_req(run, &stage, "bk-2", 1, &[], &next_vals))
            .await
            .is_err()
    );
    let transfer_err = recovery::transfer(&pool, run, SQLITE_BACKEND, "during-barrier-transfer")
        .await
        .unwrap_err();
    assert!(transfer_err
        .to_string()
        .contains("review_storage_lifecycle_busy"));

    // Interrupt/cancel second capture -> last_verified_backup stays first_receipt.backup_id.
    recovery::cancel_backup(&pool, &second.backup_id).await?;
    let last_id: String = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(last_id, first_receipt.backup_id);

    // Retry capture succeeds and updates last_verified_backup.
    let retry = recovery::begin_backup(&pool, &dir.path().join("backup-3")).await?;
    let retry_receipt = recovery::complete_backup(&pool, &retry).await?;
    let last_id_after: String = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton=1",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(last_id_after, retry_receipt.backup_id);
    assert!(retry
        .destination
        .join("review_storage.pg_dump.sql")
        .is_file());
    Ok(())
}

/// Case: restore-known-suffix-or-hold-gap
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_restore_known_suffix_or_hold_gap() -> Result<()> {
    let (dir, pool, run, stage, pg) = setup_postgres().await?;
    let (_workspace, check) = approved_readback_check(&pool, run).await?;
    let g1_vals = BTreeMap::from([("proposal_review_a".into(), "gen1-body".into())]);
    outputs::commit(&pool, &commit_req(run, &stage, "g1", 0, &[], &g1_vals)).await?;

    let backup = recovery::begin_backup(&pool, &dir.path().join("backup-a")).await?;
    let receipt = recovery::complete_backup(&pool, &backup).await?;

    // Accept generation 2 after backup A and archive it.
    let g2_vals = BTreeMap::from([("proposal_review_b".into(), "gen2-archived".into())]);
    let g2 = outputs::commit(&pool, &commit_req(run, &stage, "g2", 1, &[], &g2_vals)).await?;
    let e2: i64 = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=? AND generation=?",
    )
    .bind(run.to_string())
    .bind(g2)
    .fetch_one(&pool)
    .await?;
    recovery::archive_event(&pool, e2, &dir.path().join("archives")).await?;

    // Revoke proposal_review_a for alice after backup A.
    let alice = Recipient::Principal {
        run_id: run,
        principal_id: "alice".into(),
    };
    access::configure(
        &pool,
        run,
        0,
        &[PolicyRule {
            recipient: alice.clone(),
            source_name: "proposal_review_a".into(),
            allowed: false,
        }],
    )
    .await?;

    // Simulate PG data loss and restore into fresh schema/tables -> gen 1 & 2 restored!
    sqlx::raw_sql("DROP TABLE review_storage_decisions, review_storage_outputs, review_storage_candidates CASCADE")
        .execute(&pg)
        .await?;
    let gaps = recovery::restore_postgresql(&pool, &receipt.destination, &pg).await?;
    assert!(gaps.is_empty());
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_b", 2)
            .await?
            .context("restored g2")?
            .content,
        "gen2-archived"
    );

    // Current trusted policy remains in effect after restore.
    assert!(access::authorize_sources(
        &pool,
        &alice,
        &[SourceProvenance::WorkflowOutput {
            source: SourceReference {
                run_id: run,
                name: "proposal_review_a".into(),
                producing_generation: 1,
                source_sha256: db::evidence_spool::sha256_hex(b"gen1-body"),
            }
        }],
    )
    .await
    .is_err());

    // Now accept gen 3 WITHOUT archiving, lose PG, and verify explicit gap + held route!
    let active_route = storage::route(&pool, run).await?;
    assert_eq!(active_route.backend, POSTGRES_BACKEND);
    assert_eq!(active_route.state, "active");
    let g3_vals = BTreeMap::from([("proposal_review_c".into(), "gen3-unarchived".into())]);
    outputs::commit(&pool, &commit_req(run, &stage, "g3", 2, &[], &g3_vals)).await?;
    sqlx::raw_sql("DROP TABLE review_storage_decisions, review_storage_outputs, review_storage_candidates CASCADE")
        .execute(&pg)
        .await?;
    let gaps_missing = recovery::restore_postgresql(&pool, &receipt.destination, &pg).await?;
    assert_eq!(gaps_missing, vec![(run.to_string(), 3)]);
    assert_eq!(storage::route(&pool, run).await?.state, "held");
    let g3_receipt = candidates::accepted_receipt(&pool, run, "g3")
        .await?
        .context("g3 receipt")?;
    assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            // Declaration preflight and operational recovery state are separate.
            "status": "pass", "backend_decision": "release", "failure_reasons": [],
            "hold_conditions": [], "storage_backend": "postgresql_v1",
            "route_admission_state": "held", "accepted_run_generation": 3,
            "accepted_receipt_id": g3_receipt["candidate_id"],
            "recovery_point_id": receipt.backup_id,
            "recovery_gap": {"generation": 3, "reason": "accepted_data_missing"},
            "search_policy_revision": 1,
            "new_postgresql_admission_enabled": false, "history_search_admission_enabled": false
        }),
    )
    .await?;
    Ok(())
}

/// Case: route-transfer-fences-old-candidate
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_route_transfer_fences_old_candidate() -> Result<()> {
    let (_dir, pool, run, stage, _pg) = setup_postgres().await?;
    let g1_vals = BTreeMap::from([("proposal_review_a".into(), "producing-g1".into())]);
    outputs::commit(&pool, &commit_req(run, &stage, "g1", 0, &[], &g1_vals)).await?;
    let g2_vals = BTreeMap::from([("proposal_review_b".into(), "g2-body".into())]);
    outputs::commit(&pool, &commit_req(run, &stage, "g2", 1, &[], &g2_vals)).await?;

    // Pause an old candidate prepared before transfer.
    let stale_vals = BTreeMap::from([("proposal_review_c".into(), "stale".into())]);
    let stale_req = commit_req(run, &stage, "stale-cand", 2, &[], &stale_vals);
    let old_cand = outputs::prepare(&pool, &stale_req).await?;

    // Transfer postgresql_v1 -> sqlite_indexed_v1: increments route_epoch and copies history.
    let transfer = recovery::transfer(&pool, run, SQLITE_BACKEND, "transfer-to-sqlite").await?;
    assert_eq!(transfer.backend, SQLITE_BACKEND);
    assert!(transfer.epoch > 2);

    // Old candidate fails settlement due to route_epoch mismatch.
    let op = class_a_operation(
        "workflow_outputs.commit",
        WriteLane::CriticalBarrier,
        "stale-cand",
    );
    let mut tx = begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert!(outputs::commit_prepared_tx(&mut tx, &old_cand)
        .await
        .is_err());
    tx.rollback().await?;

    // Snapshot G2 resolves unchanged output A to original producing_generation=1.
    let a_at_g2 = outputs::read_at(&pool, run, "proposal_review_a", 2)
        .await?
        .context("A at G2")?;
    assert_eq!(a_at_g2.generation, 1);
    assert_eq!(a_at_g2.content, "producing-g1");
    Ok(())
}

/// Case: route-policy-or-runtime-mismatch
#[tokio::test]
async fn case_route_policy_or_runtime_mismatch() -> Result<()> {
    let (pool, run, _stage) = setup_sqlite().await?;
    let default_route = storage::route(&pool, run).await?;
    assert_eq!(default_route.backend, SQLITE_BACKEND);
    assert_eq!(default_route.epoch, 1);
    assert_eq!(default_route.state, "active");

    // Newer schema version refuses older runtime downgrade.
    let dir = TempDir::new()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("newer.db").display()
    );
    let newer = db::pool::create_pool(&url).await?;
    let current_ver = db::migrate::binary_schema_version();
    sqlx::query("INSERT INTO _sqlx_migrations(version,description,installed_on,success,checksum,execution_time) VALUES(?,'future',CURRENT_TIMESTAMP,1,X'00',1)")
        .bind(current_ver + 10)
        .execute(&newer)
        .await?;
    newer.close().await;
    let err = db::migrate::run_preflight(&url, None).await.unwrap_err();
    assert!(
        format!("{err:?}").contains("FutureSchema")
            || err.to_string().to_lowercase().contains("future")
            || err.to_string().to_lowercase().contains("newer"),
        "expected newer-schema guard error, got: {err}"
    );
    Ok(())
}

/// Case: missing-declaration-holds-scheduling
#[tokio::test]
async fn case_missing_declaration_holds_scheduling() -> Result<()> {
    let dir = TempDir::new()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("preflight.db").display()
    );
    let pool = db::pool::create_pool(&url).await?;
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;
    let run = test_run(dir.path());
    db::repos::ideas::insert(
        &pool,
        &domain::idea::Idea {
            id: run.idea_id,
            title: "P115".into(),
            body: "review-storage".into(),
            workspace_root_path: None,
            project_key: None,
            status: domain::idea::IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await?;
    db::repos::runs::insert(&pool, &run).await?;

    let eval = implementation_run_start_rollout_contract_preflight(&pool, &run, None).await?;
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::MissingContract);
    assert_eq!(eval.check.decision, RolloutContractDecision::Hold);
    assert_four_lane_readback(
        &pool,
        run.id,
        &eval.check,
        serde_json::json!({
            "status": "missing_contract", "backend_decision": "hold",
            "failure_reasons": ["missing_rollout_contract_check"],
            "hold_conditions": ["missing_rollout_contract_check"]
        }),
    )
    .await?;
    for lane in ["run_report", "mcp", "release_receipt", "graphql"] {
        let readback = rollout_contract_readback_for_lane(&pool, run.id, &eval.check, lane).await?;
        assert_eq!(readback["status"], "missing_contract");
        if lane == "graphql" {
            assert_eq!(readback["backendDecision"], "hold");
            assert_eq!(readback["sourceLane"], "graphql");
        } else {
            assert_eq!(readback["backend_decision"], "hold");
            assert_eq!(readback["source_lane"], lane);
        }
    }
    Ok(())
}

/// Case: static-pass-does-not-enable-storage
#[tokio::test]
async fn case_static_pass_does_not_enable_storage() -> Result<()> {
    let dir = TempDir::new()?;
    let url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("preflight-pass.db").display()
    );
    let pool = db::pool::create_pool(&url).await?;
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await?;

    // Stage the actual repository P115 rollout contract & fixtures in temp workspace.
    let contract_rel = "docs/evidence/rollout-contract/review-storage/rollout-contract.json";
    let readback_rel =
        "docs/evidence/rollout-contract/review-storage/operator-readback.fixture.json";
    let neg_rel = "docs/evidence/rollout-contract/review-storage/failure-cases.fixture.json";
    for rel in [contract_rel, readback_rel, neg_rel] {
        let dst = dir.path().join(rel);
        std::fs::create_dir_all(dst.parent().unwrap())?;
        std::fs::copy(repo_root().join(rel), dst)?;
    }

    let run = test_run(dir.path());
    db::repos::ideas::insert(
        &pool,
        &domain::idea::Idea {
            id: run.idea_id,
            title: "P115".into(),
            body: "review-storage".into(),
            workspace_root_path: None,
            project_key: None,
            status: domain::idea::IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await?;
    db::repos::runs::insert(&pool, &run).await?;
    let proposal_path = dir.path().join("approved-proposal.json");
    std::fs::write(
        &proposal_path,
        serde_json::to_vec(&serde_json::json!({
            "proposal_id": "review-storage",
            "proposal_revision_id": "p115-r1",
            "rollout_contract_sidecar": contract_rel
        }))?,
    )?;
    let artifact = test_artifact(&run, &proposal_path);
    let eval =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact)).await?;
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert_eq!(eval.check.status, RolloutContractStatus::Pass);
    assert_eq!(eval.check.decision, RolloutContractDecision::Release);

    // 4-lane readback parity matches operator-readback.fixture.json and keeps admissions closed.
    let fixture: Value = serde_json::from_slice(&std::fs::read(repo_root().join(readback_rel))?)?;
    assert_eq!(fixture["status"], "pass");
    assert_eq!(fixture["backend_decision"], "release");
    assert_eq!(fixture["new_postgresql_admission_enabled"], false);
    assert_eq!(fixture["history_search_admission_enabled"], false);

    for lane in ["run_report", "mcp", "release_receipt", "graphql"] {
        let readback = rollout_contract_readback_for_lane(&pool, run.id, &eval.check, lane).await?;
        let lane_fixture = &fixture["parity_lanes"][lane];
        assert_eq!(readback["status"], lane_fixture["status"]);
        if lane == "graphql" {
            assert_eq!(readback["backendDecision"], lane_fixture["backendDecision"]);
            assert_eq!(readback["sourceLane"], lane_fixture["sourceLane"]);
            assert_eq!(readback["storageBackend"], lane_fixture["storageBackend"]);
            assert_eq!(readback["routeEpoch"], lane_fixture["routeEpoch"]);
            assert_eq!(
                readback["routeAdmissionState"],
                lane_fixture["routeAdmissionState"]
            );
            assert_eq!(readback["newPostgresqlAdmissionEnabled"], false);
            assert_eq!(readback["historySearchAdmissionEnabled"], false);
            assert_eq!(readback["nativeBehavioralGateStatus"], "not_run");
            assert_eq!(readback["placementTrialStatus"], "not_run");
            for field in REVIEW_STORAGE_READBACK_FIELDS {
                let camel = review_storage_readback_camel_key(field);
                assert!(
                    readback.as_object().unwrap().contains_key(camel),
                    "graphql lane missing {camel}"
                );
            }
        } else {
            assert_eq!(
                readback["backend_decision"],
                lane_fixture["backend_decision"]
            );
            assert_eq!(readback["source_lane"], lane_fixture["source_lane"]);
            assert_eq!(readback["storage_backend"], lane_fixture["storage_backend"]);
            assert_eq!(readback["route_epoch"], lane_fixture["route_epoch"]);
            assert_eq!(
                readback["route_admission_state"],
                lane_fixture["route_admission_state"]
            );
            assert_eq!(readback["new_postgresql_admission_enabled"], false);
            assert_eq!(readback["history_search_admission_enabled"], false);
            assert_eq!(readback["native_behavioral_gate_status"], "not_run");
            assert_eq!(readback["placement_trial_status"], "not_run");
            for field in REVIEW_STORAGE_READBACK_FIELDS {
                assert!(
                    readback.as_object().unwrap().contains_key(*field),
                    "{lane} lane missing {field}"
                );
            }
        }
    }

    let admission = activation::readback(&pool).await?;
    assert_eq!(admission["new_postgresql_admission_enabled"], false);
    assert_eq!(admission["history_search_admission_enabled"], false);
    Ok(())
}

/// Case: out-of-order-projector-checkpoint
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_out_of_order_projector_checkpoint() -> Result<()> {
    let (_dir, pool, run, stage, _pg) = setup_postgres().await?;
    let (_workspace, check) = approved_readback_check(&pool, run).await?;
    let alice = Recipient::Principal {
        run_id: run,
        principal_id: "alice".into(),
    };
    let g1 = outputs::commit(
        &pool,
        &commit_req(
            run,
            &stage,
            "e10",
            0,
            &[],
            &BTreeMap::from([("proposal_review_a".into(), "eventten".into())]),
        ),
    )
    .await?;
    assert_eq!(g1, 1);
    let g2 = outputs::commit(
        &pool,
        &commit_req(
            run,
            &stage,
            "e11",
            1,
            &[],
            &BTreeMap::from([("proposal_review_b".into(), "delayedeleven".into())]),
        ),
    )
    .await?;
    assert_eq!(g2, 2);
    let g3 = outputs::commit(
        &pool,
        &commit_req(
            run,
            &stage,
            "e12",
            2,
            &[],
            &BTreeMap::from([("proposal_review_c".into(), "eventtwelve".into())]),
        ),
    )
    .await?;
    assert_eq!(g3, 3);

    let events: Vec<i64> = sqlx::query_scalar(
        "SELECT event_id FROM review_storage_acceptances WHERE run_id=? ORDER BY event_id",
    )
    .bind(run.to_string())
    .fetch_all(&pool)
    .await?;
    assert_eq!(events.len(), 3);
    // Project 1st and 3rd (twice), delaying 2nd.
    search::project_event(&pool, events[0]).await?;
    let cp_after_12_dup1 = search::project_event(&pool, events[2]).await?;
    let cp_after_12_dup2 = search::project_event(&pool, events[2]).await?;
    assert_eq!(cp_after_12_dup1, events[0]);
    assert_eq!(cp_after_12_dup2, events[0]);

    let lagging = search::search(
        &pool,
        &alice,
        &search::SearchRequest {
            query: "delayedeleven".into(),
            language: "en".into(),
            review_pass_id: None,
            limit: 10,
            cursor: None,
        },
    )
    .await?;
    assert_eq!(lagging.coverage, "lagging");
    assert!(lagging.hits.is_empty());
    assert!(lagging.next_cursor.is_none());
    assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            "search_coverage": "lagging", "search_position": lagging.position,
            "accepted_run_generation": 3, "storage_backend": "postgresql_v1",
            "route_admission_state": "open"
        }),
    )
    .await?;

    // Exact read remains available throughout.
    assert_eq!(
        outputs::read_at(&pool, run, "proposal_review_b", 2)
            .await?
            .context("exact read during lag")?
            .content,
        "delayedeleven"
    );

    // Deliver delayed middle event -> contiguous checkpoint advances through events[2].
    let cp_final = search::project_event(&pool, events[1]).await?;
    assert_eq!(cp_final, events[2]);
    let complete = search::search(
        &pool,
        &alice,
        &search::SearchRequest {
            query: "delayedeleven".into(),
            language: "en".into(),
            review_pass_id: None,
            limit: 10,
            cursor: None,
        },
    )
    .await?;
    assert_eq!(complete.coverage, "complete");
    assert_eq!(complete.hits.len(), 1);
    assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            "search_coverage": "complete", "search_position": complete.position,
            "accepted_run_generation": 3, "storage_backend": "postgresql_v1",
            "route_admission_state": "open"
        }),
    )
    .await?;
    Ok(())
}

/// Case: daemon-only-keychain-roles-and-process-canary
#[test]
fn case_daemon_only_keychain_roles_and_process_canary() -> Result<()> {
    for forbidden in [
        "PGPASSWORD",
        "PGHOST",
        "PGSSLMODE",
        "PGSERVICEFILE",
        "CHAINWORKS_REVIEW_STORAGE_CONFIG",
        "CHAINWORKS_REVIEW_STORAGE_PASSWORD",
        "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN",
        "DATABASE_URL",
    ] {
        let err = acp::storage_credentials::provider_environment(&[(
            forbidden.to_owned(),
            "synthetic-canary-secret".to_owned(),
        )])
        .unwrap_err();
        assert!(!err.to_string().contains("synthetic-canary-secret"));
    }
    Ok(())
}

/// Case: disable-new-admission-preserves-existing-route
#[tokio::test]
async fn case_disable_new_admission_preserves_existing_route() -> Result<()> {
    let (pool, run, _stage) = setup_sqlite().await?;
    storage::set_route(&pool, run, 1, POSTGRES_BACKEND).await?;
    let status = activation::disable(&pool, 0).await?;
    assert_eq!(status["new_postgresql_admission_enabled"], false);
    assert_eq!(status["history_search_admission_enabled"], false);

    // Existing run keeps its postgresql_v1 route & epoch.
    let existing = storage::route(&pool, run).await?;
    assert_eq!(existing.backend, POSTGRES_BACKEND);
    assert_eq!(existing.epoch, 2);

    // New run defaults to sqlite_indexed_v1.
    let new_run = RunId::new();
    let idea2 = IdeaId::new().to_string();
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES (?,'new','test','now')")
        .bind(&idea2)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state) VALUES (?,?,'running','wf','wf','unused','unused','now','review')")
        .bind(new_run.to_string())
        .bind(idea2)
        .execute(&pool)
        .await?;
    assert_eq!(
        storage::route(&pool, new_run).await?.backend,
        SQLITE_BACKEND
    );
    Ok(())
}

/// Case: expired-lease-and-binary-scope-cleanup
#[tokio::test]
async fn case_expired_lease_and_binary_scope_cleanup() -> Result<()> {
    let (pool, run, stage) = setup_sqlite().await?;
    let root = bodies::root_for_conn(&mut *pool.acquire().await?).await?;
    let binary = [0u8, 255, 1, 128, 42, 0];
    let ref_a = bodies::put(&root, "scope-a", &binary, "application/octet-stream").await?;
    let ref_b = bodies::put(&root, "scope-b", &binary, "application/octet-stream").await?;
    assert_eq!(bodies::read(&root, &ref_a).await?, binary);
    assert_eq!(bodies::read(&root, &ref_b).await?, binary);

    // Expired candidate lease cannot be accepted.
    let vals = BTreeMap::from([("proposal_review_a".into(), "lease-body".into())]);
    let req = commit_req(run, &stage, "lease-op", 0, &[], &vals);
    let cand = outputs::prepare(&pool, &req).await?;
    let cand_id: String = sqlx::query_scalar(
        "SELECT candidate_id FROM review_storage_candidates WHERE run_id=? AND idempotency_key='lease-op'",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    sqlx::query("UPDATE review_storage_candidates SET lease_until_ms=0 WHERE candidate_id=?")
        .bind(&cand_id)
        .execute(&pool)
        .await?;
    let op = class_a_operation(
        "workflow_outputs.commit",
        WriteLane::CriticalBarrier,
        "lease-op",
    );
    let mut tx = begin_registered_immediate_transaction(&pool, op, "test").await?;
    assert!(outputs::commit_prepared_tx(&mut tx, &cand).await.is_err());
    tx.rollback().await?;

    // Mark expired candidate for cleanup and finish idempotently; scope-b remains untouched.
    assert!(cleanup::mark_candidate(&pool, &cand_id).await?);
    cleanup::finish_candidate(&pool, &cand_id).await?;
    cleanup::finish_candidate(&pool, &cand_id).await?;
    assert_eq!(bodies::read(&root, &ref_b).await?, binary);

    // Retry with a fresh idempotency key acquires fresh lease and accepts, then reader pin protects accepted candidate.
    let retry_req = commit_req(run, &stage, "lease-op-retry", 0, &[], &vals);
    let gen = outputs::commit(&pool, &retry_req).await?;
    assert_eq!(gen, 1);
    let accepted_cand: String = sqlx::query_scalar(
        "SELECT candidate_id FROM review_storage_acceptances WHERE run_id=? AND generation=1",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    let pin = cleanup::pin_reader(&pool, &accepted_cand).await?;
    assert!(!cleanup::mark_candidate(&pool, &accepted_cand).await?);
    cleanup::release_reader(&pool, &pin).await?;
    Ok(())
}

/// Case: placement-primary-interval-controls-decision
#[test]
fn case_placement_primary_interval_controls_decision() -> Result<()> {
    // Even if comparison.passed were marked true and metadata commits were fast,
    // tier=10 fresh_publication_p95_ms [45, 48, 47, 46] >= control max 12 MUST hold
    // with placement_metric_regression.
    let regressed = serde_json::json!({
        "passed": true,
        "windows": [
            {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 10.0},
            {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 12.0},
            {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 11.0},
            {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 12.0},
            {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 45.0},
            {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 48.0},
            {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 47.0},
            {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 46.0}
        ]
    });
    let err = activation::validate_placement_comparison_json(&regressed).unwrap_err();
    assert!(matches!(
        err.downcast_ref::<ActivationError>(),
        Some(ActivationError::PlacementMetricRegression)
    ));
    assert_eq!(err.to_string(), "placement_metric_regression");

    let passing = serde_json::json!({
        "passed": true,
        "windows": [
            {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 10.0},
            {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 12.0},
            {"concurrency": 10, "backend": "sqlite_indexed_v1", "fresh_publication_p95_ms": 11.0},
            {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 9.0},
            {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 11.5},
            {"concurrency": 10, "backend": "postgresql_v1", "fresh_publication_p95_ms": 10.5}
        ]
    });
    activation::validate_placement_comparison_json(&passing)?;
    Ok(())
}

/// Case: admission-requires-all-proof-and-budgets
#[tokio::test]
async fn case_admission_requires_all_proof_and_budgets() -> Result<()> {
    let (pool, run, _stage) = setup_sqlite().await?;
    let (_workspace, check) = approved_readback_check(&pool, run).await?;
    let budgets = OperatingBudgets {
        rpo_seconds: 60,
        rto_seconds: 120,
        backup_pause_seconds: 60,
        minimum_free_disk_bytes: 10 * 1024 * 1024 * 1024,
        new_paid_services_allowed: false,
        max_recurring_cost_usd: Some(0.0),
    };
    // Placement and search admission targets are separate; search cannot be enabled without verified backend & search proof.
    let err_place =
        activation::attest_and_enable_target(&pool, 0, budgets.clone(), AdmissionTarget::Placement)
            .await
            .unwrap_err();
    assert!(matches!(
        err_place.downcast_ref::<ActivationError>(),
        Some(ActivationError::ProofRequired)
    ));
    assert_eq!(
        err_place.to_string(),
        "review_storage_native_proof_required"
    );
    let err_search =
        activation::attest_and_enable_target(&pool, 0, budgets, AdmissionTarget::Search)
            .await
            .unwrap_err();
    assert!(matches!(
        err_search.downcast_ref::<ActivationError>(),
        Some(ActivationError::ProofRequired)
    ));
    assert_eq!(
        err_search.to_string(),
        "review_storage_native_proof_required"
    );
    let status = activation::readback(&pool).await?;
    assert_eq!(status["new_postgresql_admission_enabled"], false);
    assert_eq!(status["history_search_admission_enabled"], false);
    assert_eq!(status["reason"], "native_proof_required");
    assert_eq!(status["search_reason"], "search_quality_proof_required");
    assert_four_lane_readback(
        &pool,
        run,
        &check,
        serde_json::json!({
            "status": "pass", "backend_decision": "release", "failure_reasons": [],
            "hold_conditions": [], "storage_backend": "sqlite_indexed_v1",
            "new_postgresql_admission_enabled": false, "history_search_admission_enabled": false,
            "native_behavioral_gate_status": "not_run", "placement_trial_status": "not_run"
        }),
    )
    .await?;
    Ok(())
}

/// Case: operating-budget-missing
#[test]
fn case_operating_budget_missing() -> Result<()> {
    let valid = serde_json::json!({
        "rpo_seconds": 60,
        "rto_seconds": 120,
        "backup_pause_seconds": 60,
        "minimum_free_disk_bytes": 10737418240_u64,
        "new_paid_services_allowed": false
    });
    let parsed = activation::parse_and_validate_operating_budgets(&valid)?;

    // Missing any required field yields operating_budget_missing.
    for key in [
        "rpo_seconds",
        "rto_seconds",
        "backup_pause_seconds",
        "minimum_free_disk_bytes",
        "new_paid_services_allowed",
    ] {
        let mut incomplete = valid.clone();
        incomplete.as_object_mut().unwrap().remove(key);
        let err = activation::parse_and_validate_operating_budgets(&incomplete).unwrap_err();
        assert!(matches!(
            err.downcast_ref::<ActivationError>(),
            Some(ActivationError::OperatingBudgetMissing)
        ));
        assert_eq!(err.to_string(), "operating_budget_missing");
    }

    // Exceeded/paid/zero limits yield operating_budget_exceeded.
    let mut paid = valid.clone();
    paid["new_paid_services_allowed"] = serde_json::json!(true);
    let err_paid = activation::parse_and_validate_operating_budgets(&paid).unwrap_err();
    assert_eq!(err_paid.to_string(), "operating_budget_exceeded");

    let exceeded_recovery = serde_json::json!({
        "backup_pause_ms": 61000.0,
        "restore_with_archive_ms": 1000.0,
        "restore_without_archive_ms": 1000.0,
        "archive_loss_interval_ms": 1000.0,
        "available_disk_bytes": 10737418240_u64,
        "budgets": {"new_paid_services": 0}
    });
    let err_rec =
        activation::validate_measured_budgets_against_recovery(&parsed, &exceeded_recovery)
            .unwrap_err();
    assert_eq!(err_rec.to_string(), "operating_budget_exceeded");
    Ok(())
}

/// Case: daemon-only-keychain-roles-and-process-canary (PostgreSQL 3-role separation)
#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn case_daemon_only_keychain_roles_and_process_canary_postgres() -> Result<()> {
    let (_dir, _pool, _run, _stage, pg) = setup_postgres().await?;
    storage::backend::provision_roles(&pg, None).await?;
    let report = storage::backend::verify_role_separation(&pg).await?;
    assert_eq!(report.migration_role, "review_storage_migration");
    assert_eq!(report.runtime_role, "review_storage_runtime");
    assert_eq!(report.backup_role, "review_storage_backup");
    assert!(report
        .verified_tables
        .iter()
        .any(|t| t == "review_storage_candidates"));
    assert!(report
        .verified_tables
        .iter()
        .any(|t| t == "review_storage_outputs"));
    assert!(report
        .verified_tables
        .iter()
        .any(|t| t == "review_storage_decisions"));
    Ok(())
}
