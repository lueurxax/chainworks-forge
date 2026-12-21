use super::*;
use crate::repos::workflow_outputs::{self, CommitOutputs};
use domain::ids::{ArtifactId, IdeaId, StageExecutionId};
use std::collections::BTreeMap;

async fn setup() -> Result<(PgPool, RunId, String, tempfile::TempDir)> {
    let dir = tempfile::tempdir()?;
    let pool = crate::pg_fixture::registered(&format!(
        "{}",
        dir.path().join("repair.db").display()
    ))
    .await?;
    let (run, idea, stage) = (
        RunId::new(),
        IdeaId::new(),
        StageExecutionId::new().to_string(),
    );
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'test','test','now')")
        .bind(idea.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','unused','unused','now')").bind(run.to_string()).bind(idea.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(&pool).await?;
    let values = BTreeMap::from([(
        "proposal_review_audit".into(),
        r#"{"status":"implemented","release_evidence_status":"ready"}"#.into(),
    )]);
    workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "seed",
            inputs: &[],
            outputs: &values,
        },
    )
    .await?;
    insert(
        &pool,
        run,
        "old",
        &format!("chainworks://runs/{run}/workflow-outputs/1/proposal_review_audit"),
    )
    .await?;
    Ok((pool, run, stage, dir))
}
async fn insert(pool: &PgPool, run: RunId, id: &str, path: &str) -> Result<()> {
    sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,source_generation_verified,valid,partial,warnings_json,validation_errors_json,canonical_dimensions_json,output_settlement,created_at) VALUES($1,$2,$3,'audit_report_v1','audit/report.json',$4,'implemented','invalid',1,0,0,'[]','[]','{}','valid_outputs_from_completed_execution','2026-12-10T00:00:00Z')")
        .bind(id).bind(run.to_string()).bind(ArtifactId::new().to_string()).bind(path).execute(pool).await?;
    Ok(())
}
async fn apply(
    pool: &PgPool,
    prepared: &artifact_contracts::PreparedNormalizationRepair,
) -> Result<Option<u64>> {
    let op = class_a_operation(
        "review_storage.repair_finish",
        WriteLane::ProjectionInvalidation,
        "guard-test",
    );
    let mut tx = begin_registered_immediate_transaction(pool, op, "test").await?;
    let result = artifact_contracts::apply_normalization_repair_tx(&mut tx, prepared).await?;
    tx.commit().await?;
    Ok(result)
}

#[tokio::test]
async fn review_storage_repair_rejects_changed_route_hash_generation_and_row() -> Result<()> {
    for race in [
        "route_epoch",
        "source_hash",
        "source_generation",
        "source_location",
        "row",
        "active",
    ] {
        let (pool, run, _, _dir) = setup().await?;
        let prepared = artifact_contracts::prepare_normalization_repair(&pool, run, "")
            .await?
            .unwrap();
        match race {
            "route_epoch" => {
                sqlx::query("UPDATE review_storage_routes SET epoch=epoch+1 WHERE run_id=$1")
                    .bind(run.to_string())
                    .execute(&pool)
                    .await?;
            }
            "source_hash" => {
                sqlx::query("INSERT INTO workflow_output_objects(sha256,size_bytes,inline_body) VALUES($1,0,decode('','hex'))").bind("0".repeat(64)).execute(&pool).await?;
                sqlx::query("UPDATE workflow_output_versions SET sha256=$1 WHERE run_id=$2 AND name='proposal_review_audit'").bind("0".repeat(64)).bind(run.to_string()).execute(&pool).await?;
            }
            "source_generation" => {
                // A logical delete is forbidden while this version has a location.
                // Simulate physical loss in this disposable namespace only.
                crate::pg_fixture::require_owner(&pool, crate::pg_fixture::server().await?).await?;
                let lost = sqlx::query("DELETE FROM public.workflow_output_versions
                    WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1
                      AND name='proposal_review_audit' AND generation=1")
                    .bind(run.to_string()).execute(&pool).await?;
                assert_eq!(lost.rows_affected(), 1);
            }
            "source_location" => {
                let id: String = sqlx::query_scalar(
                    "SELECT candidate_id FROM review_storage_acceptances WHERE run_id=$1",
                )
                .bind(run.to_string())
                .fetch_one(&pool)
                .await?;
                let hash:String=sqlx::query_scalar("SELECT sha256 FROM workflow_output_versions WHERE run_id=$1 AND name='proposal_review_audit'").bind(run.to_string()).fetch_one(&pool).await?;
                let change = sqlx::query("UPDATE review_storage_locations SET access_scope_id='new-scope'
                    WHERE run_id=$1 AND name='proposal_review_audit' AND generation=1
                      AND candidate_id=$2 AND sha256=$3 AND access_scope_id<>'new-scope'")
                    .bind(run.to_string()).bind(id).bind(hash).execute(&pool).await?;
                assert_eq!(change.rows_affected(), 1);
            }
            "row" => {
                sqlx::query("UPDATE artifact_contract_generations SET warnings_json='[\"changed\"]' WHERE run_id=$1").bind(run.to_string()).execute(&pool).await?;
            }
            _ => {
                insert(&pool, run, "newer", "unused").await?;
                sqlx::query("INSERT INTO active_artifact_contracts(run_id,contract_id,generation_id,updated_at) VALUES($1,'audit_report_v1','newer','now')").bind(run.to_string()).execute(&pool).await?;
            }
        }
        assert_eq!(apply(&pool, &prepared).await?, None, "{race}");
        let valid: i64 = sqlx::query_scalar(
            "SELECT valid FROM artifact_contract_generations WHERE generation_id='old'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(valid, 0, "{race}: stale basis must not modify the row");
        if race == "route_epoch" {
            enqueue_run(&pool, run).await?;
            assert_eq!(step(&pool).await?.repaired, 1, "fresh basis must converge");
        }
    }
    Ok(())
}

#[tokio::test]
async fn review_storage_repair_persists_cursor_and_does_not_replace_newer_active_contract(
) -> Result<()> {
    let (pool, run, _, _dir) = setup().await?;
    insert(&pool, run, "newer", "unused").await?;
    sqlx::query("UPDATE artifact_contract_generations SET valid=1,canonical_status='implemented',created_at='2026-12-11T00:00:00Z' WHERE generation_id='newer'").execute(&pool).await?;
    sqlx::query("INSERT INTO active_artifact_contracts(run_id,contract_id,generation_id,updated_at) VALUES($1,'audit_report_v1','newer','now')").bind(run.to_string()).execute(&pool).await?;
    enqueue_run(&pool, run).await?;
    assert_eq!(step(&pool).await?.repaired, 1);
    let active: String =
        sqlx::query_scalar("SELECT generation_id FROM active_artifact_contracts WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(active, "newer");
    assert_eq!(step(&pool).await?.repaired, 0);
    let state: String =
        sqlx::query_scalar("SELECT state FROM review_storage_deferred_repairs WHERE run_id=$1")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await?;
    assert_eq!(state, "complete");
    Ok(())
}

#[tokio::test]
async fn review_storage_repair_applies_projection_without_reading_file_under_writer() -> Result<()>
{
    let (pool, run, _, dir) = setup().await?;
    let raw = dir.path().join("audit.json");
    std::fs::write(&raw, r#"{"release_evidence_status":"ready"}"#)?;
    sqlx::query("UPDATE runs SET artifact_root=$1 WHERE id=$2")
        .bind(dir.path().to_str())
        .bind(run.to_string())
        .execute(&pool)
        .await?;
    sqlx::query(
        "UPDATE artifact_contract_generations SET raw_path='audit.json' WHERE generation_id='old'",
    )
    .execute(&pool)
    .await?;
    let prepared = artifact_contracts::prepare_normalization_repair(&pool, run, "")
        .await?
        .unwrap();
    std::fs::remove_file(raw)?;
    assert_eq!(apply(&pool, &prepared).await?, Some(1));
    let projection = artifact_contracts::find_run_state_projection(&pool, run)
        .await?
        .unwrap();
    assert_eq!(
        projection.active_index_json["contracts"]["audit_report_v1"]["status"],
        "implemented"
    );
    assert_eq!(
        projection.active_index_json["contracts"]["audit_report_v1"]["release_evidence_status"],
        "ready"
    );
    Ok(())
}

#[tokio::test]
async fn review_storage_repair_outage_does_not_starve_other_run_and_retries_durably() -> Result<()>
{
    let (pool, run, _, dir) = setup().await?;
    // A real missing exact source fails before acquiring the writer.
    sqlx::query("UPDATE artifact_contract_generations SET raw_path=$1 WHERE generation_id='old'")
        .bind(format!(
            "chainworks://runs/{run}/workflow-outputs/1/missing"
        ))
        .execute(&pool)
        .await?;
    let other = RunId::new();
    let idea: String = sqlx::query_scalar("SELECT idea_id FROM runs WHERE id=$1")
        .bind(run.to_string())
        .fetch_one(&pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'completed','test','test','unused','unused','now')").bind(other.to_string()).bind(idea).execute(&pool).await?;
    insert(&pool, other, "healthy", "not-needed").await?;
    sqlx::query("UPDATE artifact_contract_generations SET contract_id='docs_report_v1',raw_status='aligned' WHERE generation_id='healthy'").execute(&pool).await?;
    enqueue_run(&pool, run).await?;
    enqueue_run(&pool, other).await?;
    let report = step(&pool).await?;
    assert_eq!(
        (report.attempted, report.repaired, report.deferred),
        (2, 1, 1)
    );
    let diagnostic:(String,String,i64)=sqlx::query_as("SELECT cursor_generation_id,last_error,attempts FROM review_storage_deferred_repairs WHERE run_id=$1").bind(run.to_string()).fetch_one(&pool).await?;
    assert_eq!(
        diagnostic,
        (
            String::new(),
            "review_storage_repair_source_unavailable".into(),
            1
        )
    );
    // Closing/reopening loses no cursor or pending repair. Startup discovery
    // finds completed runs too; repair is not tied to their advancement.
    let path = dir.path().join("repair.db");
    pool.close().await;
    let reopened =
        crate::pg_fixture::registered(&format!("{}", path.display())).await?;
    sqlx::query("UPDATE artifact_contract_generations SET raw_path=$1 WHERE generation_id='old'")
        .bind(format!(
            "chainworks://runs/{run}/workflow-outputs/1/proposal_review_audit"
        ))
        .execute(&reopened)
        .await?;
    let worker = start(reopened.clone()).await?;
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let valid: i64 = sqlx::query_scalar(
                "SELECT valid FROM artifact_contract_generations WHERE generation_id='old'",
            )
            .fetch_one(&reopened)
            .await?;
            if valid == 1 {
                break Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    worker.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn shutdown_drains_the_claimed_repair_before_returning() -> Result<()> {
    let (pool, run, _, _dir) = setup().await?;
    // Skip discovery so only repair_finish can be waiting on this row.
    sqlx::query("UPDATE artifact_contract_generations SET valid=1 WHERE run_id=$1")
        .bind(run.to_string()).execute(&pool).await?;
    enqueue_run(&pool, run).await?;
    let mut lock = pool.begin().await?;
    let blocker: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM review_storage_deferred_repairs WHERE run_id=$1 FOR UPDATE",
    ).bind(run.to_string()).fetch_one(&mut *lock).await?;
    let mut worker = start(pool.clone()).await?;
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                    WHERE $1=ANY(pg_blocking_pids(pid))
                    AND query LIKE '%UPDATE review_storage_deferred_repairs SET cursor_generation_id%')",
            ).bind(blocker).fetch_one(&pool).await?;
            if blocked {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await??;
    worker.cancellation.cancel();
    let early = tokio::time::timeout(Duration::from_millis(40), &mut worker.task).await;
    lock.rollback().await?;
    assert!(early.is_err(), "worker abandoned the blocked repair_finish");
    worker.shutdown_checked().await?;
    let saved: (String, i64) = sqlx::query_as(
        "SELECT state,attempts FROM review_storage_deferred_repairs WHERE run_id=$1",
    ).bind(run.to_string()).fetch_one(&pool).await?;
    assert_eq!(saved, ("complete".to_owned(), 1));
    Ok(())
}
