//! A push or upload that was recorded in the ledger but never sent. Its daemon
//! died, or its dispatch transaction failed, after the lease was committed.
//!
//! These tests drive the real executor. Until P117 lands, a versioned release
//! stops at its approval query (`COALESCE(<boolean>, 0)`), and the receiver and
//! Xcode fixtures are absent. Remove `ignore` when P117 is merged.
use super::*;
use domain::side_effect::{EffectKind, PrepareEffectIntent, SideEffectId};
use engine::side_effects::{run_unresolved_effects_preflight, DurableEffectCoordinator};
use serde_json::json;

/// Leave exactly the committed state of `prepare_and_lease`, under the key the
/// native executor derives for the same logical release.
pub(super) async fn abandon_before_dispatch(
    pool: &sqlx::PgPool,
    stage: &StageExecution,
    kind: EffectKind,
    target: String,
    request: serde_json::Value,
) -> SideEffectId {
    let identity = serde_json::to_vec(&(stage.run_id, &stage.stage_id, &kind, &target)).unwrap();
    DurableEffectCoordinator::new(pool.clone(), "stopped-daemon".into())
        .prepare_and_lease(PrepareEffectIntent {
            run_id: stage.run_id,
            stage_execution_id: stage.id,
            agent_execution_id: None,
            effect_kind: kind,
            target_key: target,
            idempotency_key: format!("forge-release-v1:{}", db::evidence_spool::sha256_hex(&identity)),
            idempotency_key_version: 1,
            request_fingerprint: "undispatched".into(),
            request_fingerprint_version: 1,
            expected_evidence_json: Some(json!({ "request": request }).to_string()),
            evidence_root: None,
            deadline_at: None,
        })
        .await
        .unwrap()
        .effect_id
}

/// Recover the ledger once the lease of `effect` is over.
pub(super) async fn recover_after_lease(pool: &sqlx::PgPool, run_id: RunId, effect: &SideEffectId) {
    sqlx::query("UPDATE side_effects SET lease_expires_at=$1 WHERE id=$2")
        .bind((Utc::now() - chrono::Duration::seconds(1)).to_rfc3339())
        .bind(effect.as_ref())
        .execute(pool)
        .await
        .unwrap();
    let watchdog = DurableEffectCoordinator::new(pool.clone(), "next-daemon".into());
    assert_eq!(watchdog.watchdog_pass().await.unwrap(), 1);
    run_unresolved_effects_preflight(pool, &run_id, "retry")
        .await
        .expect("an effect that was never sent must not hold the run");
}

/// Queue one release task under a new attempt of the same stage.
async fn retry_task(pool: &sqlx::PgPool, stage: &StageExecution, index: u64) -> BackgroundExecutor {
    let (agent, inputs, outputs) = [
        ("commit_and_push_to_github", json!([]), json!(["release_manifest", "git_push_receipt"])),
        (
            "build_archive_and_push_connect",
            json!(["release_manifest", "git_push_receipt"]),
            json!(["release_bundle_manifest", "connect_upload_receipt"]),
        ),
    ][index as usize]
        .clone();
    let run_id = stage.run_id;
    sqlx::query("DELETE FROM work_items WHERE run_id=$1 AND status='pending'")
        .bind(run_id.to_string())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE runs SET status='running',current_state=$1 WHERE id=$2")
        .bind(&stage.stage_id)
        .bind(run_id.to_string())
        .execute(pool)
        .await
        .unwrap();
    let retry = make_stage(StageExecutionId::new(), run_id, &stage.stage_id);
    stages::insert(pool, &retry).await.unwrap();
    WorkQueue::new(pool.clone())
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some(retry.stage_id.clone()),
            json!({
                "run_id":run_id,"stage_id":retry.stage_id,"stage_execution_id":retry.id,"agent_id":agent,
                "task_name":agent,"task_inputs":inputs,"task_outputs":outputs,"task_index":index,"total_tasks":2,
                "provider":"claude","model":"test","effort":"low","session_reuse_scope":null
            }),
        )
        .await
        .unwrap();
    versioned_release_pairs::restart(pool)
}

/// Status, dispatch marker and attempt count of the effects of one kind.
async fn ledger(pool: &sqlx::PgPool, run_id: RunId, kind: &str) -> Vec<(String, i64, i64)> {
    sqlx::query_as(
        "SELECT status,external_write_attempted,
                (SELECT count(*) FROM side_effect_attempts a WHERE a.side_effect_id=e.id)
         FROM side_effects e WHERE run_id=$1 AND effect_kind=$2 ORDER BY created_at",
    )
    .bind(run_id.to_string())
    .bind(kind)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "versioned releases need the approval query and fixtures from P117"]
async fn versioned_push_never_dispatched_is_sent_once_by_a_later_attempt() {
    use std::os::unix::fs::PermissionsExt;
    enable_release_side_effects();
    let pool = test_pool().await;
    let temp = tempfile::tempdir().unwrap();
    let (repo, remote) = init_release_repo(temp.path());
    let updates = Path::new(&remote).join("received-updates");
    let hook = Path::new(&remote).join("hooks/post-receive");
    std::fs::write(&hook, "#!/bin/sh\ncat >> received-updates\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (idea, run_id) = (make_idea(IdeaId::new()), RunId::new());
    let stage = make_stage(StageExecutionId::new(), run_id, "state_11_manual_release");
    let mut run = make_run(run_id, idea.id, &repo, temp.path().to_str().unwrap());
    configure_release_plan_paths(&mut run);
    set_delivery_target(&mut run, "http://127.0.0.1:9/upload".into());
    let executor = versioned_release_pairs::start(&pool, run, &stage, &idea, false).await;
    let intent = json!({
        "root": repo, "branch": "release/test", "commit_sha": "0".repeat(40), "receiver_sha256": "0".repeat(64),
        "manifest_effect_id": "earlier-commit", "approval_id": null, "generation": 0
    });
    let target = "refs/heads/release/test".to_string();
    let abandoned = abandon_before_dispatch(&pool, &stage, EffectKind::GitPush, target, intent).await;

    // The lease is still live: its owner may yet dispatch.
    let refused = process_until_publish_failure(&executor).await;
    assert!(format!("{refused:#}").contains("requires_effect_reconciliation"), "{refused:#}");
    assert!(!updates.exists());
    drop(executor);

    recover_after_lease(&pool, run_id, &abandoned).await;
    let executor = retry_task(&pool, &stage, 0).await;
    versioned_release_pairs::drive_to_generation(&pool, run_id, &executor, 1).await;
    assert_eq!(std::fs::read_to_string(&updates).unwrap().lines().count(), 1);
    assert_eq!(
        ledger(&pool, run_id, "git_push").await,
        [("reconciled".into(), 0, 1), ("settled".into(), 1, 1)]
    );
}

#[tokio::test]
#[ignore = "versioned releases need the approval query and fixtures from P117"]
async fn versioned_upload_never_dispatched_is_sent_once_by_a_later_attempt() {
    enable_release_side_effects();
    let pool = test_pool().await;
    let temp = tempfile::tempdir().unwrap();
    let (repo, _) = init_release_repo(temp.path());
    versioned_release_pairs::install_build_fixture(&repo);
    let (idea, run_id) = (make_idea(IdeaId::new()), RunId::new());
    let stage = make_stage(StageExecutionId::new(), run_id, "state_11_manual_release");
    let artifacts = temp.path().join("artifacts");
    std::fs::create_dir(&artifacts).unwrap();
    let mut run = make_run(run_id, idea.id, &repo, artifacts.to_str().unwrap());
    configure_release_plan_paths(&mut run);
    // Settle the push and the archive, and stop before any upload is recorded.
    let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    set_delivery_target(&mut run, format!("http://127.0.0.1:{unused}/upload"));
    let mut config: DeliveryConfiguration =
        serde_json::from_str(run.delivery_configuration_json.as_deref().unwrap()).unwrap();
    let executor = versioned_release_pairs::start(&pool, run, &stage, &idea, false).await;
    let error = process_until_publish_failure(&executor).await;
    assert!(format!("{error:#}").contains("connect receiver unavailable"), "{error:#}");
    drop(executor);

    let storage = temp.path().join("receiver");
    let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&storage, false);
    config.release_target_id = Some(receiver.target.clone());
    sqlx::query("UPDATE runs SET delivery_configuration_json=$1 WHERE id=$2")
        .bind(serde_json::to_string(&config).unwrap())
        .bind(run_id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let checksum: String = sqlx::query_scalar(
        "SELECT forge.field(forge.field(observed_evidence_summary_json,'$.content'),'$.checksum_sha256')
         FROM side_effects WHERE run_id=$1 AND effect_kind='build_archive' AND status='settled'",
    )
    .bind(run_id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    let target = format!("connect://sandbox:{}:{checksum}", receiver.target);
    let abandoned = abandon_before_dispatch(&pool, &stage, EffectKind::ConnectUpload, target, json!({})).await;

    recover_after_lease(&pool, run_id, &abandoned).await;
    let executor = retry_task(&pool, &stage, 1).await;
    versioned_release_pairs::drive_to_generation(&pool, run_id, &executor, 2).await;
    // The receiver keeps its own SQLite journal.
    let received = Command::new("/usr/bin/sqlite3")
        .arg("-readonly")
        .arg(storage.join("receiver.db"))
        .arg("SELECT (SELECT COUNT(*) FROM requests),(SELECT COUNT(*) FROM uploads)")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&received.stdout).trim(), "1|1");
    assert_eq!(
        ledger(&pool, run_id, "connect_upload").await,
        [("reconciled".into(), 0, 1), ("settled".into(), 1, 1)]
    );
}
