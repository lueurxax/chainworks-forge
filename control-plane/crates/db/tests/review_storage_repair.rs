use anyhow::Result;
use db::repos::{
    artifact_contracts,
    workflow_outputs::{self, CommitOutputs},
};
use domain::ids::{ArtifactId, IdeaId, RunId, StageExecutionId};
use sqlx::PgPool;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

async fn open(path: &std::path::Path) -> Result<PgPool> {
    let pool = crate::pg_fixture::open(&format!("{}", path.display())).await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    Ok(pool)
}
async fn seed(pool: &PgPool) -> Result<(RunId, String)> {
    let (run, idea, stage) = (
        RunId::new(),
        IdeaId::new(),
        StageExecutionId::new().to_string(),
    );
    sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES($1,'repair','repair','now')")
        .bind(idea.to_string())
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES($1,$2,'running','test','test','unused','unused','now')").bind(run.to_string()).bind(idea.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'review','review','running','now')").bind(&stage).bind(run.to_string()).execute(pool).await?;
    Ok((run, stage))
}
async fn legacy(pool: &PgPool, run: RunId, generation: i64, id: &str) -> Result<()> {
    sqlx::query("INSERT INTO artifact_contract_generations(generation_id,run_id,artifact_id,contract_id,canonical_path,raw_path,raw_status,canonical_status,source_generation_verified,valid,partial,warnings_json,validation_errors_json,canonical_dimensions_json,output_settlement,created_at) VALUES($1,$2,$3,'audit_report_v1','audit/report.json',$4,'implemented','invalid',1,0,0,'[]','[\"legacy vocabulary\"]','{}','valid_outputs_from_completed_execution','2026-12-10T00:00:00Z')")
        .bind(id).bind(run.to_string()).bind(ArtifactId::new().to_string()).bind(format!("chainworks://runs/{run}/workflow-outputs/{generation}/proposal_review_audit")).execute(pool).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicit isolated PostgreSQL fixture"]
async fn review_storage_legacy_repair_resumes_after_outage_without_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pool = open(&dir.path().join("source.db")).await?;
    let (run, stage) = seed(&pool).await?;
    let pg = crate::pg_fixture::server().await?;
    db::review_storage::verify_backend(&pg).await?;
    db::review_storage::install_backend(&pool, pg.clone()).await?;
    crate::pg_fixture::require_route(&pool, run, 1, db::review_storage::POSTGRES_BACKEND).await?;
    let outputs = BTreeMap::from([(
        "proposal_review_audit".into(),
        serde_json::json!({"status":"implemented","release_evidence_status":"ready","legacy_context":"x".repeat(2*1024*1024)}).to_string(),
    )]);
    let generation = workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "audit",
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await?;
    legacy(&pool, run, generation, "legacy-audit").await?;
    let (cold,cleanup)=crate::pg_fixture::cold_unprimed(&pool,dir.path().join("repair-archive")).await?;
    let result = artifact_contracts::repair_contract_status_normalization(&cold, run).await;
    assert!(
        result.is_ok(),
        "outage must durably defer normalization: {result:?}"
    );
    assert_eq!(result?, 0);
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM review_storage_deferred_repairs WHERE run_id=$1 AND state='pending'",
    )
    .bind(run.to_string())
    .fetch_one(&cold)
    .await?;
    assert_eq!(pending, 1);
    let stalled = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let (stall_flag, entry_count, wake) = (stalled.clone(), entered.clone(), release.clone());
    let restored = cold.options().clone().min_connections(0)
        .max_connections(2)
        .before_acquire(move |_, _| {
            let (flag, entries, wake) = (stall_flag.clone(), entry_count.clone(), wake.clone());
            Box::pin(async move {
                if flag.load(Ordering::SeqCst) {
                    entries.fetch_add(1, Ordering::SeqCst);
                    wake.notified().await;
                }
                Ok(true)
            })
        })
        .connect_with((*cold.connect_options()).clone())
        .await?;
    // Prime the isolated pool; its controlled outage affects this reader only.
    let first = restored.acquire().await?;
    let second = restored.acquire().await?;
    drop((first, second));
    stalled.store(true, Ordering::SeqCst);
    db::review_storage::install_backend(&cold, restored.clone()).await?;
    let worker = db::review_storage::repair::start(cold.clone()).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        // Prefetch and durable repair independently reach the external boundary.
        while entered.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    // The command pool can continue while both body reader connections stall.
    let other = tokio::time::timeout(Duration::from_millis(500), seed(&cold)).await??;
    assert_ne!(other.0, run);
    let local = BTreeMap::from([("local_output".into(), "independent control service".into())]);
    assert_eq!(
        tokio::time::timeout(
            Duration::from_millis(500),
            workflow_outputs::commit(
                &cold,
                &CommitOutputs {
                    run_id: other.0,
                    stage_execution_id: &other.1,
                    agent_execution_id: None,
                    expected_generation: 0,
                    idempotency_key: "local",
                    inputs: &[],
                    outputs: &local
                }
            )
        )
        .await??,
        1
    );
    stalled.store(false, Ordering::SeqCst);
    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let valid:i64=sqlx::query_scalar("SELECT valid FROM artifact_contract_generations WHERE generation_id='legacy-audit'").fetch_one(&cold).await?;
            if valid==1 { break Ok::<_,anyhow::Error>(()); }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await??;
    let projection = artifact_contracts::find_run_state_projection(&cold, run)
        .await?
        .expect("worker must apply the canonical projection, not merely warm bytes");
    assert_eq!(
        projection.active_index_json["contracts"]["audit_report_v1"]["status"],
        "implemented"
    );
    assert_eq!(
        projection.active_index_json["contracts"]["audit_report_v1"]["release_evidence_status"],
        "ready"
    );
    worker.shutdown().await;
    // Replayed enqueue/step never duplicates generations or changes acceptance.
    db::review_storage::repair::enqueue_run(&cold, run).await?;
    assert_eq!(
        db::review_storage::repair::step_run(&cold, run)
            .await?
            .repaired,
        0
    );
    assert_eq!(
        workflow_outputs::current_generation(&cold, run).await?,
        generation
    );
    db::review_storage::validation_prefetch::shutdown(&cold).await?;
    restored.close().await;
    cold.close().await;
    cleanup.await??;
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
