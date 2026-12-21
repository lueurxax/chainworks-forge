use super::*;
use anyhow::Result;

async fn observe_publications(pool: &PgPool) -> Result<crate::pg_fixture::WriteProbe> {
    // A nonterminal publication can be superseded before the async
    // export catches up. Count committed revisions, ignoring upsert attempts
    // and updates of applied_revision alone.
    crate::pg_fixture::WriteProbe::at_commit(pool,"run_progress","INSERT OR UPDATE",
        "TG_OP='INSERT' OR OLD.revision<NEW.revision",
        "INSERT INTO @log@(entry) VALUES(json_build_array(NEW.run_id,NEW.run_status,NEW.current_state)::text)",true).await
}

async fn publications(
    probe: &crate::pg_fixture::WriteProbe,
    run: RunId,
) -> Result<Vec<(String, Option<String>)>> {
    let mut result = Vec::new();
    for row in probe.entries().await? {
        let (id, status, state): (String, String, Option<String>) = serde_json::from_str(&row)?;
        if id == run.to_string() {
            result.push((status, state));
        }
    }
    Ok(result)
}

async fn item(pool: &PgPool, run: RunId) -> Result<WorkItem> {
    work_items::find_by_id(pool, &format!("advance-{run}"))
        .await?
        .context("advance fixture")
}

async fn workflow(pool: &PgPool, run: RunId, state: &str) -> Result<()> {
    let workflow = serde_json::json!({
        "schema_version": 1, "workflow": {"id": "advance"},
        "initial_state": "review", "states": {
            "review": {"type": "manual_gate", "label": "Review", "owner": "worker",
                "approval": "required", "transitions": [{"to": "done", "when": "true"}]},
            "done": {"type": "end", "label": "Done", "owner": "worker"}
        }
    })
    .to_string();
    let catalog = serde_json::json!({
        "schema_version": 1,
        "backend_profiles": {"worker": {"provider": "claude", "model": "fixture"}},
        "permission_profiles": {"ORCH": {}},
        "contracts": {"LeadResolutionContract": {"format": "json", "required_fields": ["resolution_mode"]}},
        "agents": [{"id": "worker", "backend_profile": "worker", "system_role": "lead",
            "permission_profile": "ORCH", "lead_resolution_contract": "LeadResolutionContract", "prompt": "Fixture"}]
    })
    .to_string();
    sqlx::query(
        "UPDATE runs SET current_state=$1, workflow_yaml_path='frozen.yaml', agent_catalog_yaml_path='agents.yaml',
         workflow_snapshot_json=$2, workflow_snapshot_hash=$3, catalog_snapshot_json=$4, catalog_snapshot_hash=$5 WHERE id=$6",
    )
    .bind(state)
    .bind(&workflow)
    .bind(db::evidence_spool::sha256_hex(workflow.as_bytes()))
    .bind(&catalog)
    .bind(db::evidence_spool::sha256_hex(catalog.as_bytes()))
    .bind(run.to_string())
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE stage_executions SET stage_id='review', status='completed' WHERE run_id=$1",
    )
    .bind(run.to_string())
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn native_advance_publication_bare_end_exports_one_checkpoint() -> Result<()> {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    workflow(&pool, run, "done").await?;
    let probe = observe_publications(&pool).await?;
    executor.process_item(item(&pool, run).await?).await?;
    let observed = publications(&probe, run).await?;
    assert_eq!(observed, [("completed".into(), Some("done".into()))]);
    let status: String = sqlx::query_scalar("SELECT status FROM run_summaries WHERE run_id=$1")
        .bind(run.to_string())
        .fetch_one(&pool)
        .await?;
    assert_eq!(status, "completed");
    writer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn native_advance_publication_transition_publishes_once_before_enqueue() -> Result<()> {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    workflow(&pool, run, "review").await?;
    let probe = observe_publications(&pool).await?;
    let _before = crate::pg_fixture::WriteProbe::install(
        &pool,
        "work_items",
        "INSERT",
        "NEW.kind='advance_run' AND NOT EXISTS(SELECT 1 FROM public.run_progress p
            WHERE p.store_id=NEW.store_id AND p.run_id=NEW.run_id AND p.current_state='done')",
        "RAISE EXCEPTION 'enqueue before publication'",
    )
    .await?;
    executor.process_item(item(&pool, run).await?).await?;
    db::session_store::flush_execution(&pool).await?;
    let actual: (i64, i64) = sqlx::query_as(
        "SELECT revision, applied_revision FROM public.run_progress
         WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1")
        .bind(run.to_string()).fetch_one(&pool).await?;
    assert_eq!(actual.0, actual.1);
    let observed = publications(&probe, run).await?;
    assert_eq!(observed, [("running".into(), Some("done".into()))]);
    let successors: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='advance_run'
         AND forge.field(payload_json,'$.reason')='state_transition' AND status='pending'",
    )
    .bind(run.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(successors, 1);
    writer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn native_advance_publication_is_scoped_to_the_current_attempt_and_run() -> Result<()> {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(2).await;
    sqlx::query("UPDATE runs SET status='failed'")
        .execute(&pool)
        .await?;
    let probe = observe_publications(&pool).await?;
    let first = item(&pool, runs[0]).await?;
    let second = item(&pool, runs[1]).await?;
    tokio::try_join!(
        executor.process_item(first.clone()),
        executor.process_item(second)
    )?;
    executor.process_item(first).await?;
    let a = publications(&probe, runs[0]).await?;
    let b = publications(&probe, runs[1]).await?;
    assert_eq!(a, [("failed".into(), None), ("failed".into(), None)]);
    assert_eq!(b, [("failed".into(), None)]);
    writer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn native_advance_publication_retry_requires_a_confirmed_checkpoint() -> Result<()> {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    workflow(&pool, run, "done").await?;
    // Distinguish the durable request from its acknowledgement. The
    // first must survive a failed export so a restart can apply it.
    let probe = crate::pg_fixture::WriteProbe::at_commit(&pool,"run_progress","INSERT OR UPDATE",
        "NEW.applied_revision=NEW.revision",
        "INSERT INTO @log@(entry) VALUES(json_build_array(NEW.run_id,NEW.run_status,NEW.current_state)::text)",true).await?;
    let fault = crate::pg_fixture::WriteProbe::install(
        &pool,
        "run_progress",
        "INSERT OR UPDATE",
        "NEW.applied_revision=NEW.revision",
        "RAISE EXCEPTION 'checkpoint unavailable'",
    )
    .await?;
    let mut retry = item(&pool, run).await?;
    let failure = executor.process_item(retry.clone()).await;
    assert!(failure.is_err(), "must not acknowledge a failed checkpoint");
    let before = publications(&probe, run).await?;
    assert!(before.is_empty());
    assert!(sqlx::query_scalar::<_, bool>(
        "SELECT applied_revision<revision FROM run_progress WHERE run_id=$1"
    ).bind(run.to_string()).fetch_one(&pool).await?);
    fault.remove().await?;
    retry.last_error = Some("progress_publication_pending".into());
    executor.process_item(retry).await?;
    let after = publications(&probe, run).await?;
    assert_eq!(
        after.first(),
        Some(&("completed".into(), Some("done".into())))
    );
    writer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn native_advance_publication_refreshes_a_changed_cursor() -> Result<()> {
    let (_root, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    workflow(&pool, run, "review").await?;
    let probe = observe_publications(&pool).await?;
    let _after = crate::pg_fixture::WriteProbe::install(
        &pool,
        "work_items",
        "INSERT",
        "NEW.kind='advance_run'",
        "UPDATE forge.runs SET current_state='review' WHERE id=NEW.run_id",
    )
    .await?;
    executor.process_item(item(&pool, run).await?).await?;
    db::session_store::flush_execution(&pool).await?;
    let actual: (i64, i64) = sqlx::query_as(
        "SELECT revision, applied_revision FROM public.run_progress
         WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1")
        .bind(run.to_string()).fetch_one(&pool).await?;
    assert_eq!(actual.0, actual.1);
    let observed = publications(&probe, run).await?;
    assert_eq!(
        observed,
        [
            ("running".into(), Some("done".into())),
            ("running".into(), Some("review".into()))
        ]
    );
    writer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn native_advance_publication_includes_delivery_receipt_backfill() -> Result<()> {
    let (root, pool, writer, executor, runs) = advance_progress_tests::fixture(1).await;
    let run = runs[0];
    let delivery = serde_json::json!({
        "repo_identifier":"fixture", "repo_root":root.path(), "base_branch":"main",
        "target_branch":"review", "worktree_base_path":root.path()
    });
    sqlx::query(
        "UPDATE runs SET status='failed', delivery_configuration_json=$1, worktree_root=$2",
    )
    .bind(delivery.to_string())
    .bind(root.path().join("review").to_str().unwrap())
    .execute(&pool)
    .await?;
    sqlx::query("UPDATE stage_executions SET stage_id='commit_and_push_to_github'")
        .execute(&pool)
        .await?;
    let probe = observe_publications(&pool).await?;
    executor.process_item(item(&pool, run).await?).await?;
    let artifacts = artifacts::list_by_run(&pool, run).await?;
    assert_eq!(
        artifacts
            .iter()
            .filter(|a| a.name == "delivery_receipt")
            .count(),
        1
    );
    let observed = publications(&probe, run).await?;
    assert_eq!(observed, [("failed".into(), None), ("failed".into(), None)]);
    writer.shutdown().await;
    Ok(())
}
