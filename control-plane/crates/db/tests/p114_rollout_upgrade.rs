use std::{borrow::Cow, collections::BTreeMap, sync::Arc};

use anyhow::Result;
use db::migrate::{self, DbStateKind, MIGRATOR};
use db::repos::workflow_outputs::{self, CommitOutputs};
use domain::ids::{IdeaId, RunId, StageExecutionId};
use sqlx::{migrate::Migrator, sqlite::SqlitePoolOptions};

#[tokio::test]
async fn populated_pre_p114_database_preserves_accepted_bundle_during_upgrade() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pre-p114.db");
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let old = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await?;
    let previous = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|migration| migration.version < 112)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(&old).await?;
    let run = RunId::new();
    let idea = IdeaId::new().to_string();
    let stage = StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO ideas (id,title,body,created_at) VALUES (?,'test','test','2026-12-10T00:00:00Z')")
        .bind(&idea).execute(&old).await?;
    sqlx::query("INSERT INTO runs (id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES (?,?,'running','wf','wf','unused','unused','2026-12-10T00:00:00Z')")
        .bind(run.to_string()).bind(&idea).execute(&old).await?;
    sqlx::query("INSERT INTO stage_executions (id,run_id,stage_id,label,status,started_at) VALUES (?,?,'review','review','running','2026-12-10T00:00:00Z')")
        .bind(&stage).bind(run.to_string()).execute(&old).await?;

    db::writer::register_shared_writer(&old, Arc::new(db::writer::DbWriter::new(old.clone())))
        .await?;
    let outputs = BTreeMap::from([
        ("proposal".into(), "accepted old proposal".into()),
        ("coverage".into(), "accepted old coverage".into()),
    ]);
    let req = CommitOutputs {
        run_id: run,
        stage_execution_id: &stage,
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "legacy-first-publication",
        inputs: &[],
        outputs: &outputs,
    };
    // Persist the rows the old executable owned. The current commit path also
    // writes later migration tables and therefore cannot be used here.
    sqlx::query("INSERT INTO workflow_output_generations VALUES (?,?,?,NULL,0,'[]',?,?,?)")
        .bind(run.to_string())
        .bind(1_i64)
        .bind(&stage)
        .bind(req.idempotency_key)
        .bind("0".repeat(64))
        .bind("2026-12-10T00:00:00Z")
        .execute(&old)
        .await?;
    for (name, body) in &outputs {
        use sha2::{Digest, Sha256};
        let body: &String = body;
        let hash = format!("{:x}", Sha256::digest(body.as_bytes()));
        sqlx::query("INSERT INTO workflow_output_objects VALUES (?,?,?)")
            .bind(&hash)
            .bind(body.len() as i64)
            .bind(body.as_bytes())
            .execute(&old)
            .await?;
        sqlx::query(
            "INSERT INTO workflow_output_versions (run_id,generation,name,sha256) VALUES (?,1,?,?)",
        )
        .bind(run.to_string())
        .bind(name)
        .bind(&hash)
        .execute(&old)
        .await?;
    }
    old.close().await;

    let upgrade = migrate::run_preflight(&url, Some(dir.path())).await?;
    assert_eq!(upgrade.classified_as, DbStateKind::TrackedSubset);
    assert!(upgrade.backup_path.unwrap().is_file());
    let pool = db::pool::create_pool(&url).await?;
    let decision: Option<String> =
        sqlx::query_scalar("SELECT mode FROM p114_run_admissions WHERE run_id=?")
            .bind(run.to_string())
            .fetch_optional(&pool)
            .await?;
    assert_eq!(
        decision, None,
        "historic runs may not be enrolled by migration"
    );
    assert_eq!(workflow_outputs::current_generation(&pool, run).await?, 1);
    for (name, body) in outputs {
        let version = workflow_outputs::read_at(&pool, run, &name, 1)
            .await?
            .unwrap();
        assert_eq!(version.generation, 1);
        assert_eq!(version.content, body);
    }
    let private_history_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workflow_proposal_draft_revisions")
            .fetch_one(&pool)
            .await?;
    assert_eq!(private_history_count, 0);
    // SQLx's historical engine must refuse a schema with versions it does not
    // know. The live daemon's typed preflight uses the same version ordering.
    assert!(
        matches!(previous.run(&pool).await, Err(sqlx::migrate::MigrateError::VersionMissing(version)) if version >= 112)
    );
    Ok(())
}

use db;
#[path = "support/p114_fixture.rs"]
mod p114_fixture;

#[tokio::test]
async fn p114_author_metric_excludes_reviewer_calls_and_counts_each_short_turn() -> Result<()> {
    let f = p114_fixture::Fixture::seed("sqlite::memory:").await?;
    let run = f.basis.run_id;
    sqlx::query("INSERT INTO p114_run_admissions(run_id,enable_revision,mode,status,reasons_json,workflow_sha256,catalog_sha256) VALUES (?,0,'targeted_v1','pass','[]',?,?)")
        .bind(run.to_string()).bind("1".repeat(64)).bind("2".repeat(64)).execute(&f.pool).await?;
    let reviewer = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) SELECT ?,stage_execution_id,owner_id,'independent_reviewer',provider,'running',started_at FROM agent_executions WHERE id=?")
        .bind(&reviewer).bind(&f.agent).execute(&f.pool).await?;
    for (agent, key, state) in [(&f.agent,"primary","unknown"), (&f.agent,"draft_repair:1","unknown"),
        (&f.agent,"not_sent","not_sent"), (&reviewer,"review","unknown")] {
        sqlx::query("INSERT INTO review_provider_calls(agent_execution_id,call_key,run_id,started_at_us,send_state) VALUES (?,?,?,1,?)")
            .bind(agent).bind(key).bind(run.to_string()).bind(state).execute(&f.pool).await?;
    }
    assert_eq!(db::repos::p114_rollout::metrics(&f.pool, Some(run)).await?.p114_author_calls_total, 2);
    Ok(())
}

#[tokio::test]
async fn p114_metrics_charge_rejected_repairs_and_publication_once() -> Result<()> {
    use db::repos::{p114_rollout as metrics, workflow_outputs::drafts::*};
    use serde_json::json;

    let fixture = p114_fixture::Fixture::seed("sqlite::memory:").await?;
    let run = fixture.basis.run_id;
    let now = chrono::Utc::now();
    sqlx::query("UPDATE runs SET started_at=? WHERE id=?")
        .bind(now - chrono::Duration::seconds(2))
        .bind(run.to_string())
        .execute(&fixture.pool)
        .await?;
    let mut tx = fixture.pool.begin().await?;
    metrics::insert_admission_tx(
        &mut tx,
        run,
        &metrics::Admission {
            enable_revision: 0,
            mode: "targeted_v1".into(),
            status: "pass".into(),
            reasons_json: "[]".into(),
            workflow_sha256: "1".repeat(64),
            catalog_sha256: "2".repeat(64),
        },
    )
    .await?;
    for _ in 0..2 {
        metrics::record_author_call_tx(&mut tx, run, &fixture.agent, now).await?;
        metrics::record_hold_tx(
            &mut tx,
            run,
            "interrupted-repair",
            "p114_repair_send_requires_reconciliation",
            now,
        )
        .await?;
        metrics::record_checker_cost_tx(
            &mut tx,
            "external-cost-1",
            &metrics::CheckerCost {
                source_sha256: "3".repeat(64),
                category: "maintenance".into(),
                duration_ms: 4200,
            },
            now,
            "operator",
        )
        .await?;
    }
    tx.commit().await?;

    let root = import_submission_with_budget(&fixture.pool, &fixture.basis, 3).await?;
    let grant = issue_grant(
        &fixture.pool,
        &fixture.grant(
            &root.draft_revision_id,
            AmendmentScope::Json {
                allowed_paths: vec!["/decision".into()],
                allowed_operations: vec!["replace".into()],
                logical_item: None,
            },
        ),
    )
    .await?;
    let amend_request = |key: &str, path: &str, value| {
        fixture.amendment(
            &root,
            &grant,
            key,
            vec![DraftOperation::Json {
                output_name: "proposal_revision_summary".into(),
                op: "replace".into(),
                path: path.into(),
                value: Some(value),
            }],
        )
    };
    let rejected = amend_request("rejected", "/items/1/status", json!("closed"));
    for _ in 0..2 {
        assert!(matches!(
            amend(&fixture.pool, &rejected)
                .await
                .unwrap_err()
                .downcast_ref(),
            Some(workflow_outputs::OutputError::Scope)
        ));
    }
    let accepted = amend_request("accepted", "/decision", json!("fixed"));
    let receipt = amend(&fixture.pool, &accepted).await?;
    assert_eq!(amend(&fixture.pool, &accepted).await?, receipt);
    let repaired = fixture.tip().await?;
    let recovered_agent = domain::ids::AgentExecutionId::new().to_string();
    sqlx::query("UPDATE agent_executions SET status='cancelled' WHERE id=?")
        .bind(&fixture.agent)
        .execute(&fixture.pool)
        .await?;
    sqlx::query("UPDATE artifact_source_generation_claims SET claim_state='superseded',superseded_by_agent_execution_id=?,superseded_at='now' WHERE agent_execution_id=?")
        .bind(&recovered_agent).bind(&fixture.agent).execute(&fixture.pool).await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES (?,?,?,'proposal_writer','test','running','now')")
        .bind(&recovered_agent).bind(&fixture.stage).bind(&fixture.stage).execute(&fixture.pool).await?;
    sqlx::query("UPDATE work_items SET attempt_count=2,payload_json=json_set(payload_json,'$.workflow_output_execution',?,'$.p058_claimed.agent_execution_id',?) WHERE id=?")
        .bind(&recovered_agent).bind(&recovered_agent).bind(&fixture.agent).execute(&fixture.pool).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at) VALUES (?1,?2,?2,?3,?4,'now','now')")
        .bind(run.to_string()).bind(&fixture.stage).bind(&recovered_agent).bind(&fixture.agent)
        .execute(&fixture.pool).await?;
    for _ in 0..2 {
        let recovered = workflow_outputs::interrupted_submission(
            &fixture.pool,
            run,
            &fixture.stage,
            &fixture.agent,
            &recovered_agent,
            1,
        )
        .await?
        .expect("reclaim must reuse the persisted submission");
        assert_eq!(recovered.agent_execution_id, fixture.agent);
    }
    let commit = CommitOutputs {
        run_id: run,
        stage_execution_id: &fixture.stage,
        agent_execution_id: Some(&recovered_agent),
        expected_generation: 1,
        idempotency_key: "one-bundle",
        inputs: &[],
        outputs: &repaired.outputs,
    };
    assert_eq!(workflow_outputs::commit(&fixture.pool, &commit).await?, 2);
    assert_eq!(workflow_outputs::commit(&fixture.pool, &commit).await?, 2);
    let totals = metrics::metrics(&fixture.pool, None).await?;
    assert_eq!(totals.p114_targeted_repair_admissions_total, 1);
    assert_eq!(totals.p114_author_calls_total, 1);
    assert_eq!(totals.p114_repair_attempts_total, 2);
    assert_eq!(totals.p114_bundle_publications_total, 1);
    assert_eq!(totals.p114_recovery_reuses_total, 1);
    assert_eq!(totals.p114_hold_total, 1);
    assert_eq!(
        totals.p114_checker_development_and_maintenance_duration_ms,
        4200
    );
    assert!(totals.p114_end_to_end_duration_ms >= 1999);
    Ok(())
}
