use anyhow::{Context, Result};
use db::repos::{review_context::reviewer_assignments, review_source_access, work_items};
use domain::{
    commands::{CallerContext, Command, RetryStageCmd},
    ids::{AgentExecutionId, RunId},
    review_context::SourceReference,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use db::review_storage::recovery::cold;
use std::path::PathBuf;

async fn reopen(pool: PgPool, cleanup: crate::pg_fixture::Cleanup, dir: PathBuf)
    -> Result<(PgPool, crate::pg_fixture::Cleanup)>
{
    db::session_store::flush_execution(&pool).await?;
    let point = cold::seal_owned(&pool, &dir, None).await?;
    db::review_storage::validation_prefetch::shutdown(&pool).await?;
    pool.close().await;
    cleanup.await??;
    crate::pg_fixture::restore_fixture(dir, point).await
}

async fn operator_retry(pool: &PgPool, run: RunId, parent: &str) -> Result<String> {
    let source = work_items::find_by_id(pool, parent)
        .await?
        .context("missing parent")?;
    let payload: Value = serde_json::from_str(&source.payload_json)?;
    let stage = payload["stage_id"].as_str().unwrap();
    let execution: AgentExecutionId = payload["p058_claimed"]["agent_execution_id"]
        .as_str()
        .unwrap()
        .parse()?;
    sqlx::query("UPDATE runs SET status='blocked',current_state=$1 WHERE id=$2")
        .bind(stage)
        .bind(run.to_string())
        .execute(pool)
        .await?;
    sqlx::query("UPDATE stage_executions SET status='blocked' WHERE id=$1")
        .bind(payload["stage_execution_id"].as_str())
        .execute(pool)
        .await?;
    sqlx::query("UPDATE agent_executions SET status='failed' WHERE id=$1")
        .bind(execution.to_string())
        .execute(pool)
        .await?;
    // A real claim persists execution facts. Absence of the row instead
    // selects provider fallback for a missing-output failure. This fixture
    // retries the same frozen reviewer with unchanged provider authority.
    let facts = domain::agent::AgentExecutionRuntimeFacts::defaults_for(
        execution, chrono::Utc::now(),
    );
    db::repos::agent_execution_runtime_facts::upsert(pool, &facts).await?;
    sqlx::query("UPDATE work_items SET status='failed' WHERE id=$1")
        .bind(parent)
        .execute(pool)
        .await?;
    let handler = crate::command_handler::CommandHandler::new(
        pool.clone(),
        crate::event_bus::new_bus(64),
        crate::work_queue::WorkQueue::new(pool.clone()),
    );
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id: run,
                stage_id: stage.into(),
                consume_quota_budget_now: false,
                agent_execution_id: Some(execution),
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await?;
    let id: String = sqlx::query_scalar(
        "SELECT source_invoke_work_item_id FROM retry_stage_execution_authorities
        WHERE run_id=$1 AND source_agent_execution_id=$2",
    )
    .bind(run.to_string())
    .bind(execution.to_string())
    .fetch_one(pool)
    .await?;
    let child = work_items::find_by_id(pool, &id)
        .await?
        .context("operator retry did not enqueue")?;
    assert_eq!(
        serde_json::from_str::<Value>(&child.payload_json)?["targeted_retry"]
            ["source_work_item_id"],
        parent
    );
    Ok(id)
}

// Stand in for the worker/provider only, after the operator has committed the
// real retry authority and pending item. Pin and release use the normal readers.
async fn start_execution(pool: &PgPool, work: &str) -> Result<AgentExecutionId> {
    let item = work_items::find_by_id(pool, work).await?.unwrap();
    let mut p: Value = serde_json::from_str(&item.payload_json)?;
    let current = AgentExecutionId::new();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,provider,status,started_at) VALUES($1,$2,$2,$3,'fixture','running',$4)")
        .bind(current.to_string()).bind(p["stage_execution_id"].as_str()).bind(p["agent_id"].as_str())
        .bind(chrono::Utc::now().to_rfc3339()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO artifact_source_generation_claims(run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
        VALUES($1,$2,$3,$4,$5,clock_timestamp()::text,clock_timestamp()::text)").bind(p["run_id"].as_str()).bind(p["stage_execution_id"].as_str())
        .bind(p["stage_execution_id"].as_str()).bind(current.to_string()).bind(work).execute(&mut *tx).await?;
    p["p058_claimed"] = json!({"agent_execution_id":current,"artifact_claim_key":{
        "run_id":p["run_id"],"stage_execution_id":p["stage_execution_id"],
        "owner_kind":"stage_execution","owner_id":p["stage_execution_id"],
        "agent_execution_id":current,"source_work_item_id":work,
    }});
    sqlx::query(
        "UPDATE work_items SET status='running',attempt_count=attempt_count+1,payload_json=$1 WHERE id=$2 AND status='pending'",
    )
    .bind(p.to_string())
    .bind(work)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(current)
}

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Reference,
    MissingProjection,
    MissingManifest,
}

async fn exercise(scenario: Scenario) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = PathBuf::from(std::env::var_os("P115_POSTGRES_SEED").context("missing seed")?)
        .with_extension("assignments");
    let manifest: Value = serde_json::from_slice(&std::fs::read(dir.join("manifest.json"))?)?;
    assert_eq!(manifest["source_instance"], std::env::var("REVIEW_STORAGE_TEST_INSTANCE")?);
    let point: cold::RecoveryPoint = serde_json::from_value(manifest["point"].clone())?;
    let (mut pool, mut cleanup) = crate::pg_fixture::restore_fixture(dir.join("archive"), point).await?;
    let run: RunId = serde_json::from_value(manifest["run_id"].clone())?;
    let parent = manifest["parent"].as_str().context("missing parent key")?.to_owned();
    let item = work_items::find_by_id(&pool, &parent).await?.context("missing parent")?;
    let p: Value = serde_json::from_str(&item.payload_json)?;
    let frontier = p["p060_input_generation"].as_i64().context("missing frontier")?;
    let original = &serde_json::to_value(reviewer_assignments::resolve_assignment_conn(
        &mut *pool.acquire().await?, run, &parent, &p,
    ).await?)?;
    let missing: SourceReference = serde_json::from_value(
        original["items"][0]["criteria"][0]["sources"][0]["source"].clone(),
    )?;
    let references: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_items
        WHERE run_id=$1 AND payload_json::jsonb ? 'reviewer_assignment_ref'
          AND NOT (payload_json::jsonb ? 'p113_reviewer_assignment')")
        .bind(run.to_string()).fetch_one(&pool).await?;
    assert_eq!(references, 12, "each original reviewer must be independently referenced");
    let first = start_execution(&pool, &parent).await?;
    assert_eq!(super::pin(&pool, run, &parent, first).await?, frontier);
    let origin = parent.clone();
    let mut parent = parent;
    for attempt in 0..2 {
        let id = operator_retry(&pool, run, &parent)
            .await
            .with_context(|| format!("operator retry {attempt}"))?;
        let initial: Value = serde_json::from_str(
            &work_items::find_by_id(&pool, &id)
                .await?
                .unwrap()
                .payload_json,
        )?;
        assert!(
            initial.get(reviewer_assignments::INLINE).is_none(),
            "new retry duplicated the inline assignment"
        );
        let persistent_ref = initial[reviewer_assignments::REFERENCE].clone();
        assert_eq!(persistent_ref["source_work_item_id"], origin);
        assert_eq!(
            persistent_ref["sha256"],
            db::evidence_spool::sha256_hex(original.to_string().as_bytes())
        );
        let queued = reviewer_assignments::resolve_assignment_conn(
            &mut *pool.acquire().await?,
            run,
            &id,
            &initial,
        )
        .await?;
        assert_eq!(serde_json::to_value(queued)?, *original);
        // The daemon can finish its durable cursor before the worker gets the retry.
        while !reviewer_assignments::normalize_queued_assignments(&pool, 16)
            .await?
            .done
        {}
        assert_eq!(
            reviewer_assignments::normalize_queued_assignments(&pool, 16)
                .await?
                .scanned,
            0
        );
        if attempt == 0 {
            let mut corrupted = initial.clone();
            corrupted[reviewer_assignments::REFERENCE]["sha256"] = json!("f".repeat(64));
            assert!(reviewer_assignments::resolve_assignment_conn(
                &mut *pool.acquire().await?,
                run,
                &id,
                &corrupted
            )
            .await
            .is_err());
            assert_eq!(persistent_ref,p[reviewer_assignments::REFERENCE]);
        }
        (pool, cleanup) = reopen(pool, cleanup, temp.path().join(format!("queued-{attempt}"))).await?;
        let current = start_execution(&pool, &id).await?;
        assert_eq!(super::pin(&pool, run, &id, current).await?, frontier);
        let work = work_items::find_by_id(&pool, &id).await?.unwrap();
        let p: Value = serde_json::from_str(&work.payload_json)?;
        let assignment = reviewer_assignments::resolve_assignment_conn(
            &mut *pool.acquire().await?,
            run,
            &id,
            &p,
        )
        .await?;
        assert_eq!(serde_json::to_value(&assignment)?, *original);
        assert!(reviewer_assignments::resolve_assignment_conn(
            &mut *pool.acquire().await?,
            run,
            &parent,
            &p
        )
        .await
        .is_err());
        let target = p["stage_execution_id"].as_str().unwrap();
        let role = p["agent_id"].as_str().unwrap();
        let req: acp::ExecutionRequest = serde_json::from_value(
            json!({"run_id":run,"stage_id":p["stage_id"],"stage_execution_id":target,"agent_execution_id":current,
            "agent_id":role,"provider":"fixture","workspace_root":temp.path(),"prompt":p["prompt"]}),
        )?;
        let recipient = review_source_access::Recipient::Agent {
            run_id: run,
            stage_execution_id: target.into(),
            role_id: role.into(),
            agent_execution_id: current.to_string(),
        };
        assert_eq!(p["reviewer_assignment_ref"]["review_pass_id"], original["review_pass_id"]);
        // Damage a private recovered database only. Preserve the accepted
        // bytes so the exact projection can be restored after the refusal.
        let mut removed = Vec::new();
        if scenario != Scenario::Reference {
            let corpus: (i64, String) = sqlx::query_as(
                "SELECT v.generation,v.sha256 FROM workflow_output_versions v
                 JOIN workflow_output_generations g USING(run_id,generation)
                 WHERE v.run_id=$1 AND v.name='review_corpus_bundle_v2'
                   AND g.stage_execution_id=(SELECT stage_execution_id
                    FROM workflow_output_generations WHERE run_id=$1 AND generation=$2)",
            ).bind(run.to_string()).bind(missing.producing_generation).fetch_one(&pool).await?;
            let mut faults = vec![(missing.name.clone(),missing.producing_generation,missing.source_sha256.clone())];
            if scenario == Scenario::MissingManifest {
                faults.push(("review_corpus_bundle_v2".into(),corpus.0,corpus.1));
            }
            for (name, generation, hash) in faults {
                let row: String = sqlx::query_scalar("DELETE FROM public.workflow_output_versions v
                    WHERE store_id=current_setting('chainworks.store_id') AND run_id=$1
                      AND name=$2 AND generation=$3 AND sha256=$4 RETURNING to_jsonb(v)::text")
                    .bind(run.to_string()).bind(name).bind(generation).bind(hash)
                    .fetch_one(&pool).await?;
                removed.push(row);
            }
        }
        let version: i64 = sqlx::query_scalar(
            "SELECT coalesce((SELECT version FROM review_source_access_policies WHERE run_id=$1),0)",
        )
        .bind(run.to_string())
        .fetch_one(&pool)
        .await?;
        let denied = review_source_access::configure(
            &pool,
            run,
            version,
            &[review_source_access::PolicyRule {
                recipient,
                source_name: missing.name.clone(),
                allowed: false,
            }],
        )
        .await?;
        let error = crate::review_context_settlement::admit_provider_context(&pool, &req, &p)
            .await
            .unwrap_err();
        review_source_access::configure(&pool, run, denied, &[]).await?;
        if scenario == Scenario::MissingManifest {
            assert!(
                crate::review_context_settlement::admit_provider_context(&pool, &req, &p)
                    .await
                    .is_err()
            );
            assert!(db::repos::review_context::verify_source_metadata_tx(
                &mut *pool.acquire().await?,
                &missing
            )
            .await
            .is_err());
        } else {
            assert!(error.is::<review_source_access::AccessError>(), "{error:#}");
            crate::review_context_settlement::admit_provider_context(&pool, &req, &p).await?;
            db::repos::review_context::verify_source_metadata_tx(
                &mut *pool.acquire().await?,
                &missing,
            )
            .await?;
        }
        if scenario == Scenario::MissingManifest {
            for row in removed {
                let restored = sqlx::query("INSERT INTO public.workflow_output_versions
                    SELECT * FROM jsonb_populate_record(NULL::public.workflow_output_versions,$1::jsonb)
                    WHERE store_id=current_setting('chainworks.store_id')")
                    .bind(row).execute(&pool).await?;
                assert_eq!(restored.rows_affected(),1);
            }
        }
        (pool,cleanup) = reopen(pool, cleanup, temp.path().join(format!("released-{attempt}"))).await?;
        let child: Value = serde_json::from_str(
            &work_items::find_by_id(&pool, &id)
                .await?
                .unwrap()
                .payload_json,
        )?;
        assert!(child.get(reviewer_assignments::INLINE).is_none());
        assert_eq!(child[reviewer_assignments::REFERENCE], persistent_ref);
        assert_eq!(
            serde_json::to_value(
                reviewer_assignments::resolve_assignment_conn(
                    &mut *pool.acquire().await?,
                    run,
                    &id,
                    &child
                )
                .await?
            )?,
            *original
        );
        let source: Value = serde_json::from_str(
            &work_items::find_by_id(&pool, &origin)
                .await?
                .unwrap()
                .payload_json,
        )?;
        let issue:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_assignment_normalization_issues WHERE work_item_id=$1)")
            .bind(&origin).fetch_one(&pool).await?;
        assert!(source.get(reviewer_assignments::INLINE).is_none());
        assert_eq!(source[reviewer_assignments::REFERENCE], persistent_ref);
        assert!(!issue);
        parent = id;
    }
    db::review_storage::validation_prefetch::shutdown(&pool).await?;
    pool.close().await;
    cleanup.await??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated P113 PostgreSQL retry archive"]
async fn targeted_reviewer_pins_original_selection_and_reauthorizes_actual_execution() -> Result<()>
{
    exercise(Scenario::Reference).await
}

#[tokio::test]
#[ignore = "requires isolated P113 PostgreSQL retry archive"]
async fn postgres_retry_reconstructs_exact_source_before_authorization() -> Result<()> {
    exercise(Scenario::MissingProjection).await
}

#[tokio::test]
#[ignore = "requires isolated P113 PostgreSQL retry archive"]
async fn postgres_retry_holds_when_original_manifest_is_unavailable() -> Result<()> {
    exercise(Scenario::MissingManifest).await
}
