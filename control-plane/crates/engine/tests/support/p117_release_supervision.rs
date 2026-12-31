use super::*;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

#[tokio::test]
async fn versioned_stalled_build_releases_capacity_and_reaps_process_group() -> Result<()> {
    stalled_build(false).await
}

#[tokio::test]
async fn versioned_cancelled_build_releases_capacity_and_reaps_process_group() -> Result<()> {
    stalled_build(true).await
}

async fn stalled_build(cancel: bool) -> Result<()> {
    // Limit PATH substitution to this test's child process. The build fixture
    // starts a descendant which would outlive the parent on leader-only cleanup.
    let Ok(parent) = std::env::var("P117_STALLED_FIXTURE") else {
        let root = tempfile::tempdir()?;
        let script = root.path().join("xcodebuild");
        std::fs::write(
            &script,
            r#"#!/bin/sh
trap '' TERM
sleep 45 &
echo "$$ $!" > "$P117_STALLED_FIXTURE/pids"
wait
"#,
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))?;
        let name = std::thread::current().name().unwrap().to_owned();
        let result = Command::new(std::env::current_exe()?)
            .args(["--exact", &name, "--nocapture"])
            .env("P117_STALLED_FIXTURE", root.path())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", root.path().display()),
            )
            .output()?;
        ensure!(
            result.status.success() && root.path().join("pids").is_file(),
            "stalled fixture failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return Ok(());
    };

    enable_release_side_effects();
    let root = Path::new(&parent);
    let pool = test_pool().await;
    let (repo, _) = init_release_repo(root);
    let idea = make_idea(IdeaId::new());
    let id = RunId::new();
    let stage = make_stage(StageExecutionId::new(), id, "state_11_manual_release");
    let mut run = make_run(id, idea.id, &repo, &parent);
    configure_release_plan_paths(&mut run);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut config: Value =
        serde_json::from_str(run.delivery_configuration_json.as_ref().unwrap())?;
    config["release_target_id"] = json!(format!("http://{}/upload", listener.local_addr()?));
    let budget = if cancel { 30 } else { 2 };
    config["sandbox_delivery"] = json!({"protocol":"verified_v1", "build_timeout_seconds":budget});
    run.delivery_configuration_json = Some(config.to_string());
    let executor = versioned_release_pairs::start(&pool, run, &stage, &idea, false).await;

    let pids = root.join("pids");
    let signal = async {
        if cancel {
            tokio::time::timeout(Duration::from_secs(8), async {
                while !pids.is_file() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .context("build fixture never started")?;
            sqlx::query("UPDATE runs SET status='cancelling' WHERE id=$1")
                .bind(id.to_string())
                .execute(&pool)
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let (error, cancellation) = tokio::join!(process_until_publish_failure(&executor), signal);
    cancellation?;
    let expected = if cancel {
        "native release cancelled"
    } else {
        "native release deadline expired"
    };
    ensure!(
        format!("{error:#}").contains(expected),
        "unexpected error: {error:#}"
    );
    let ids = std::fs::read_to_string(pids)?
        .split_whitespace()
        .map(str::parse::<i32>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(ids.len(), 2);
    tokio::time::timeout(Duration::from_secs(2), async {
        // Signal zero only inspects the two fixture PIDs.
        while ids.iter().any(|pid| unsafe { libc::kill(*pid, 0) } == 0) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("native build leader or descendant survived cancellation")?;

    let (status, error, budget_persisted, attempt, agent): (String, String, f64, String, String) =
        sqlx::query_as("SELECT e.status,e.last_error,EXTRACT(EPOCH FROM (e.deadline_at::timestamptz-e.created_at::timestamptz))::float8,
                    a.exit_status,ex.status FROM side_effects e
                    JOIN side_effect_attempts a ON a.side_effect_id=e.id AND a.deadline_at=e.deadline_at
                    JOIN agent_executions ex ON ex.id=e.agent_execution_id
                    WHERE e.run_id=$1 AND e.effect_kind='build_archive'")
            .bind(id.to_string()).fetch_one(&pool).await?;
    assert_eq!(status, "needs_reconciliation");
    assert!(error.contains(expected), "{error}");
    assert!((budget_persisted - f64::from(budget)).abs() < 0.5);
    assert_eq!((attempt.as_str(), agent.as_str()), ("failed", "failed"));
    let outstanding: i64 = sqlx::query_scalar("SELECT
        (SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND status='running') +
        (SELECT COUNT(*) FROM workflow_native_release_holds WHERE run_id=$1) +
        (SELECT COUNT(*) FROM side_effects WHERE run_id=$1 AND effect_kind='connect_upload') +
        (SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=$1 AND name IN
            ('release_bundle_manifest','connect_upload_receipt','delivery_receipt'))")
        .bind(id.to_string()).fetch_one(&pool).await?;
    assert_eq!(outstanding, 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn versioned_matched_file_control_requires_receiver_acknowledgement() -> Result<()> {
    Box::pin(file_control(false, None)).await?;
    Box::pin(file_control(true, None)).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeaseFault {
    Expired,
    Deadline,
    Takeover,
    ExpiredAtSettlement,
}

#[tokio::test]
async fn versioned_file_control_expired_dispatch_reaches_no_receiver() -> Result<()> {
    Box::pin(file_control(false, Some(LeaseFault::Expired))).await?;
    Box::pin(file_control(false, Some(LeaseFault::Deadline))).await
}

#[tokio::test]
async fn versioned_file_control_stale_settlement_rolls_back_both_outcomes() -> Result<()> {
    Box::pin(file_control(false, Some(LeaseFault::Takeover))).await?;
    Box::pin(file_control(true, Some(LeaseFault::Takeover))).await?;
    Box::pin(file_control(false, Some(LeaseFault::ExpiredAtSettlement))).await?;
    Box::pin(file_control(true, Some(LeaseFault::ExpiredAtSettlement))).await
}

#[tokio::test]
async fn versioned_file_control_p113_stale_settlement_preserves_receipt_frontier() -> Result<()> {
    for drop_ack in [false, true] {
        Box::pin(run_file_control(drop_ack, Some(LeaseFault::Takeover), true)).await?;
        // A winning CAS publishes the matching success or failure snapshot.
        Box::pin(run_file_control(drop_ack, None, true)).await?;
    }
    Ok(())
}

async fn file_control(drop_ack: bool, fault: Option<LeaseFault>) -> Result<()> {
    Box::pin(run_file_control(drop_ack, fault, false)).await
}

async fn run_file_control(
    drop_ack: bool,
    fault: Option<LeaseFault>,
    review_v1: bool,
) -> Result<()> {
    enable_release_side_effects();
    let root = tempfile::tempdir()?;
    let pool = test_pool().await;
    let (repo, _) = init_release_repo(root.path());
    versioned_release_pairs::install_build_fixture(&repo);
    let storage = root.path().join("external");
    let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&storage, drop_ack);
    let idea = make_idea(IdeaId::new());
    let id = RunId::new();
    let stage = make_stage(StageExecutionId::new(), id, "state_11_manual_release");
    let artifact_root = root.path().join("artifacts");
    std::fs::create_dir(&artifact_root)?;
    let mut run = make_run(id, idea.id, &repo, artifact_root.to_str().unwrap());
    configure_release_plan_paths(&mut run);
    let mut config: Value =
        serde_json::from_str(run.delivery_configuration_json.as_ref().unwrap())?;
    config["release_target_id"] = json!(&receiver.target);
    config["sandbox_delivery"] = json!({"protocol":"verified_v1"});
    run.delivery_configuration_json = Some(config.to_string());
    let source = workflow::compiler::compile(
        run.workflow_yaml_path.as_deref().unwrap(),
        run.agent_catalog_yaml_path.as_deref().unwrap(),
    )?;
    let mut frozen: Value = serde_json::from_str(&source.workflow_snapshot_json)?;
    frozen["workflow"]["execution"]["artifact_transport"] = json!("files");
    frozen["states"]["state_6_implementation_approval"].as_object_mut().unwrap().remove("presentation_contract");
    if review_v1 {
        frozen["workflow"]["review_context_contract_version"] = json!("v1");
    }
    run.workflow_snapshot_hash = Some(db::evidence_spool::sha256_hex(
        frozen.to_string().as_bytes(),
    ));
    run.workflow_snapshot_json = Some(frozen.to_string());
    run.catalog_snapshot_hash = Some(source.catalog_snapshot_hash);
    run.catalog_snapshot_json = Some(source.catalog_snapshot_json);
    run.current_state = Some(stage.stage_id.clone());
    ideas::insert(&pool, &idea).await?;
    runs::insert(&pool, &run).await?;
    stages::insert(&pool, &stage).await?;
    let queue = WorkQueue::new(pool.clone());
    for (index, agent) in [
        "commit_and_push_to_github",
        "build_archive_and_push_connect",
    ]
    .iter()
    .enumerate()
    {
        queue.enqueue(db::work_item::WorkItemKind::InvokeAgent,Some(id),Some(stage.stage_id.clone()),json!({
            "run_id":id,"stage_id":stage.stage_id,"stage_execution_id":stage.id,"agent_id":agent,
            "task_name":agent,"task_index":index,"total_tasks":2,
            "provider":"claude","model":"test","effort":"low","session_reuse_scope":null
        })).await?;
    }
    let probe = if let Some(fault) = fault {
        // Inject at commit, after write_fact verified its RETURNING row. Limit
        // the change to this store and the transition, never its follow-up update.
        let dispatch = "NEW.relation='control_side_effects' AND NEW.facts->>'run_id'='@key@'
                        AND NEW.facts->>'effect_kind'='connect_upload' AND NEW.facts->>'status'='executing'
                        AND OLD.facts->>'status' IS DISTINCT FROM 'executing'";
        let settlement = "NEW.relation='control_side_effects' AND NEW.facts->>'run_id'='@key@'
                          AND NEW.facts->>'effect_kind'='connect_upload' AND NEW.facts->>'external_write_attempted'='1'
                          AND OLD.facts->>'external_write_attempted' IS DISTINCT FROM '1'";
        let (condition, action) = match fault {
            LeaseFault::Expired => (
                dispatch,
                "UPDATE public.publication_guards SET facts = jsonb_set(facts, '{lease_expires_at}', to_jsonb('2000-01-01T00:00:00+00:00'::text))
                 WHERE (store_id, relation, identity) = (NEW.store_id, NEW.relation, NEW.identity)",
            ),
            LeaseFault::Deadline => (
                dispatch,
                "UPDATE public.publication_guards SET facts = jsonb_set(facts, '{deadline_at}', to_jsonb('2000-01-01T00:00:00+00:00'::text))
                 WHERE (store_id, relation, identity) = (NEW.store_id, NEW.relation, NEW.identity)",
            ),
            LeaseFault::ExpiredAtSettlement => (
                settlement,
                "UPDATE public.publication_guards SET facts = jsonb_set(facts, '{lease_expires_at}', NEW.facts->'external_write_started_at')
                 WHERE (store_id, relation, identity) = (NEW.store_id, NEW.relation, NEW.identity)",
            ),
            LeaseFault::Takeover => (
                settlement,
                "UPDATE public.publication_guards SET facts = jsonb_set(facts, '{owner_instance_id}', to_jsonb('replacement'::text))
                 WHERE (store_id, relation, identity) = (NEW.store_id, NEW.relation, NEW.identity)",
            ),
        };
        Some(
            crate::pg_fixture::WriteProbe::keyed(
                &pool,
                "publication_guards",
                "UPDATE",
                condition,
                action,
                true,
                id.to_string().parse()?,
            )
            .await?,
        )
    } else {
        None
    };
    let executor = versioned_release_pairs::restart(&pool);
    let exercise = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let result = process_due_item(&executor).await;
            if let Err(error) = &result {
                ensure!(drop_ack && format!("{error:#}").contains("connect_receiver_outcome_unknown"), "{error:#}");
            }
            if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM side_effects WHERE run_id=$1 AND effect_kind='connect_upload' AND ($2 OR status IN ('settled','needs_reconciliation')))")
                .bind(id.to_string()).bind(fault.is_some()).fetch_one(&pool).await? {
                break;
            }
            ensure!(result?, "queue empty before delivery");
        }
        Ok::<_, anyhow::Error>(())
    }).await;
    if let Some(probe) = probe {
        probe.remove().await?;
    }
    exercise??;
    let (key, status): (String,String) = sqlx::query_as("SELECT idempotency_key,status FROM side_effects WHERE effect_kind='connect_upload' AND run_id=$1")
        .bind(id.to_string()).fetch_one(&pool).await?;
    assert!(key.starts_with("sandbox-upload-v1:"));
    let observed = versioned_release_pairs::p117_receiver::journal(&storage);
    if review_v1 {
        let (generations, versions, sources): (i64, i64, i64) = sqlx::query_as(
            "SELECT
                (SELECT COUNT(*) FROM workflow_output_generations WHERE run_id=$1),
                (SELECT COUNT(*) FROM workflow_output_versions WHERE run_id=$1 AND name='delivery_receipt'),
                (SELECT COUNT(*) FROM workflow_output_input_provenance WHERE run_id=$1 AND starts_with(name, '@p113_system_delivery_receipt'))"
        ).bind(id.to_string()).fetch_one(&pool).await?;
        let path = Path::new(&repo).join(".chainworks/release/delivery-receipt.json");
        if fault.is_some() {
            assert_eq!((generations, versions, sources), (0, 0, 0));
            assert!(!path.exists(), "losing worker projected a review receipt");
        } else {
            assert_eq!((generations, versions), (1, 1));
            assert!(
                sources >= 1,
                "server publication must carry its source manifest"
            );
            let artifacts = artifacts::list_by_run(&pool, id).await?;
            let receipt = artifacts
                .iter()
                .find(|row| row.name == "delivery_receipt")
                .context("P113 receipt was not indexed")?;
            let accepted =
                db::repos::workflow_outputs::read_artifact_uri(&pool, id, &receipt.file_path)
                    .await?;
            assert_eq!(accepted.generation, 1);
            assert_eq!(std::fs::read(path)?, accepted.content.as_bytes());
            let payload: Value = serde_json::from_str(&accepted.content)?;
            assert!(!payload["review_context"].is_null());
            assert_eq!(payload["release_result"]["succeeded"], json!(!drop_ack));
        }
    }
    if let Some(fault) = fault {
        let attempted = matches!(
            fault,
            LeaseFault::Takeover | LeaseFault::ExpiredAtSettlement
        );
        assert_eq!(observed.requests, i64::from(attempted));
        assert_eq!(observed.uploads.len(), usize::from(attempted));
        assert_eq!(status, "executing");
        let retained: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM side_effects e
                JOIN agent_executions a ON a.id=e.agent_execution_id
                JOIN stage_executions s ON s.id=e.stage_execution_id
                JOIN side_effect_attempts p ON p.side_effect_id=e.id
                JOIN work_items w ON w.run_id=e.run_id AND w.kind='invoke_agent'
                    AND w.payload_json::jsonb->>'agent_id'=a.agent_id
                WHERE e.run_id=$1 AND e.effect_kind='connect_upload'
                  AND e.external_write_attempted=$2 AND (e.owner_instance_id='replacement')=$3
                  AND s.status='running' AND s.settlement_kind IS NULL AND s.completed_at IS NULL
                  AND a.status='running' AND a.completed_at IS NULL AND p.completed_at IS NULL
                  AND w.status='running' AND w.completed_at IS NULL AND w.failed_at IS NULL
                  AND NOT EXISTS(SELECT 1 FROM side_effect_settlements WHERE side_effect_id=e.id)
                  AND NOT EXISTS(SELECT 1 FROM work_items WHERE run_id=e.run_id AND kind='advance_run' AND created_at>=e.created_at)
                  AND NOT EXISTS(SELECT 1 FROM artifacts WHERE run_id=e.run_id AND name IN ('connect_upload_receipt','delivery_receipt')))")
            .bind(id.to_string()).bind(i64::from(attempted)).bind(fault == LeaseFault::Takeover).fetch_one(&pool).await?;
        assert!(retained, "stale worker mutated delivery, stage or queue");
        let bundle = artifacts::list_by_run(&pool, id)
            .await?
            .into_iter()
            .find(|row| row.name == "release_bundle_manifest")
            .unwrap();
        let dir = Path::new(&bundle.file_path).parent().unwrap();
        assert!(!dir.join("connect-upload.json").exists());
        assert!(!dir.join("delivery-receipt.json").exists());
        return Ok(());
    }
    assert_eq!(
        status,
        if drop_ack {
            "needs_reconciliation"
        } else {
            "settled"
        }
    );
    assert_eq!((observed.requests, observed.uploads.len()), (1, 1));
    let versioned_release_pairs::p117_receiver::Upload {
        operation: op,
        sha256: digest,
        upload_id: upload,
    } = observed.uploads.into_iter().next().unwrap();
    assert_eq!(key, op);
    let received = std::fs::read(storage.join(&upload))?;
    assert_eq!(db::evidence_spool::sha256_hex(&received), digest);
    let artifacts = artifacts::list_by_run(&pool, id).await?;
    let get = |name| artifacts.iter().find(|row| row.name == name);
    let bundle: Value = serde_json::from_slice(&std::fs::read(
        &get("release_bundle_manifest").unwrap().file_path,
    )?)?;
    assert_eq!(
        std::fs::read(bundle["archive_path"].as_str().unwrap())?,
        received
    );
    assert_eq!(bundle["checksum_sha256"], digest);
    assert_eq!(bundle["size_bytes"], received.len());
    if drop_ack {
        assert!(get("connect_upload_receipt").is_none());
    } else {
        let receipt: Value = serde_json::from_slice(&std::fs::read(
            &get("connect_upload_receipt").unwrap().file_path,
        )?)?;
        assert_eq!(receipt["artifact_id"], upload);
        assert_eq!(receipt["destination"], receiver.target);
    }
    Ok(())
}
