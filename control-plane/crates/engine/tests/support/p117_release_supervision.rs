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
        sqlx::query_as("SELECT e.status,e.last_error,((e.deadline_at::timestamptz)-(e.created_at::timestamptz))*86400,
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
    Box::pin(file_control(false)).await?;
    Box::pin(file_control(true)).await
}

async fn file_control(drop_ack: bool) -> Result<()> {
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
    let executor = versioned_release_pairs::restart(&pool);
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let result = process_due_item(&executor).await;
            if let Err(error) = &result {
                ensure!(drop_ack && format!("{error:#}").contains("connect_receiver_outcome_unknown"), "{error:#}");
            }
            if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM side_effects WHERE run_id=$1 AND effect_kind='connect_upload' AND status IN ('settled','needs_reconciliation'))")
                .bind(id.to_string()).fetch_one(&pool).await? {
                break;
            }
            ensure!(result?, "queue empty before delivery");
        }
        Ok::<_, anyhow::Error>(())
    }).await??;
    let (key, status): (String,String) = sqlx::query_as("SELECT idempotency_key,status FROM side_effects WHERE effect_kind='connect_upload' AND run_id=$1")
        .bind(id.to_string()).fetch_one(&pool).await?;
    assert!(key.starts_with("sandbox-upload-v1:"));
    assert_eq!(
        status,
        if drop_ack {
            "needs_reconciliation"
        } else {
            "settled"
        }
    );
    let observed = crate::pg_fixture::registered(&format!(
        "{}?mode=ro",
        storage.join("receiver.db").display()
    ))
    .await?;
    let (requests, actions, op, digest, upload): (i64,i64,String,String,String) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM requests),COUNT(*),operation,sha256,upload_id FROM uploads")
        .fetch_one(&observed).await?;
    assert_eq!((requests, actions), (1, 1));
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
