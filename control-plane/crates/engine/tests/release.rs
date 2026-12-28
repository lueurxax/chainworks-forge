#[path = "support/p117_historical_upload.rs"]
mod p117_historical_upload;
#[path = "support/p117_release_supervision.rs"]
mod p117_release_supervision;
#[path = "support/release_not_performed.rs"]
mod release_not_performed;
#[path = "support/versioned_release_pairs.rs"]
mod versioned_release_pairs;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use chrono::Utc;
use db::repos::{agent_executions, artifacts, ideas, runs, stages};
use db::writer::{register_shared_writer, DbWriter};
use domain::agent::AgentStatus;
use domain::artifact::ArtifactFormat;
use domain::idea::Idea;
use domain::ids::{IdeaId, RunId, StageExecutionId};
use domain::run::{DeliveryConfiguration, Run, RunStatus};
use domain::stage::StageExecution;
use engine::event_bus;
use engine::executor::BackgroundExecutor;
use engine::orchestrator::Orchestrator;
use engine::release::connect::{ConnectPublishService, ConnectUploadReceipt, ReleaseBundleManifest};
use engine::release::git::{GitPushReceipt, GitReleaseService, ReleaseManifest};
use engine::release::receipt::{DeliveryReceipt, DeliveryReceiptBuilder, ReleaseResultSummary};
use engine::work_queue::WorkQueue;

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.expect("isolated PostgreSQL owner");
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone())))
        .await
        .expect("register shared writer");
    pool
}

async fn open_pool(db_url: &str) -> sqlx::PgPool {
    let pool = crate::pg_fixture::open(db_url).await.unwrap();
    register_shared_writer(&pool, Arc::new(DbWriter::new(pool.clone()))).await.unwrap();
    pool
}

// The indexed scheduler admits pending work through the previous whole UTC second.
// Exercise the real claim path without assuming a freshly enqueued item is due.
async fn process_due_item(executor: &BackgroundExecutor) -> anyhow::Result<bool> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if Box::pin(executor.process_next_item()).await? {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
}

async fn process_until_publish_failure(executor: &BackgroundExecutor) -> anyhow::Error {
    // Projection and advance work may settle on either side of the publish claim.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match process_due_item(executor).await {
                Err(error) => return error,
                Ok(processed) => {
                    assert!(processed, "queue emptied before the expected publish failure");
                }
            }
        }
    })
    .await
    .expect("publish failure was never observed")
}

fn enable_release_side_effects() {
    static ENABLE: std::sync::Once = std::sync::Once::new();
    ENABLE.call_once(|| unsafe {
        std::env::set_var("CHAINWORKS_RELEASE_SIDE_EFFECTS_ENABLED", "true");
    });
}

fn delivery_config(root: &str, target_branch: &str, mode: &str) -> DeliveryConfiguration {
    DeliveryConfiguration {
        repo_identifier: "repo/test".into(),
        repo_root: root.into(),
        base_branch: "main".into(),
        worktree_base_path: root.into(),
        target_branch: target_branch.into(),
        release_target_id: Some("sandbox-target".into()),
        release_mode: Some(mode.into()),
    }
}

fn make_idea(id: IdeaId) -> Idea {
    Idea { id, title: "Release idea".into(), ..crate::test_records::test_idea() }
}

fn make_run(id: RunId, idea_id: IdeaId, workspace_root: &str, artifact_root: &str) -> Run {
    let cfg = delivery_config(workspace_root, "release/test", "sandbox");
    Run {
        id,
        workflow_id: "wf-release".into(),
        workflow_title: "Release Workflow".into(),
        workspace_root: workspace_root.into(),
        artifact_root: artifact_root.into(),
        worktree_root: Some(workspace_root.into()),
        base_branch: Some("main".into()),
        target_branch: Some("release/test".into()),
        delivery_configuration_json: Some(serde_json::to_string(&cfg).expect("delivery config json")),
        ..crate::test_records::test_run(idea_id)
    }
}

fn make_stage(id: StageExecutionId, run_id: RunId, stage_id: &str) -> StageExecution {
    StageExecution {
        id,
        stage_id: stage_id.into(),
        label: "Release stage".into(),
        owner_agent: Some(stage_id.into()),
        provider: Some("claude".into()),
        model: Some("test".into()),
        stage_type: Some("release".into()),
        ..crate::test_records::test_stage(run_id)
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git").current_dir(dir).args(args).status().expect("git command");
    assert!(status.success(), "git {:?} failed", args);
}

fn git_output(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git").current_dir(dir).args(args).output().expect("git command");
    assert!(output.status.success(), "git {:?} failed", args);
    String::from_utf8(output.stdout).expect("utf8 git output")
}

fn init_release_repo_on_branch(root: &Path, branch: &str) -> (String, String) {
    let (repo_dir, remote_dir) = (root.join("repo"), root.join("origin.git"));
    std::fs::create_dir_all(&repo_dir).unwrap();
    git(root, &["init", "--bare", "origin.git"]);
    git(&repo_dir, &["init"]);
    git(&repo_dir, &["config", "user.email", "release@test.local"]);
    git(&repo_dir, &["config", "user.name", "Release Tester"]);
    git(&repo_dir, &["checkout", "-b", branch]);
    std::fs::write(repo_dir.join("README.md"), "initial\n").unwrap();
    git(&repo_dir, &["add", "-A"]);
    git(&repo_dir, &["commit", "-m", "initial"]);
    git(&repo_dir, &["remote", "add", "origin", remote_dir.to_str().unwrap()]);
    std::fs::write(repo_dir.join("release.txt"), "changed\n").unwrap();
    (repo_dir.to_string_lossy().into_owned(), remote_dir.to_string_lossy().into_owned())
}

fn init_release_repo(root: &Path) -> (String, String) {
    init_release_repo_on_branch(root, "release/test")
}

fn repo_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).expect("repo root").to_path_buf()
}

fn configure_release_plan_paths(run: &mut Run) {
    let root = repo_root();
    run.workflow_yaml_path = Some(root.join("examples/workflows/full-mvp-live.yaml").to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(root.join("examples/agents/agents.yaml").to_string_lossy().into_owned());
}

// boundary-no-op: the release scenarios use the same queue, executor and caller payloads.
fn release_executor(pool: &sqlx::PgPool) -> (WorkQueue, BackgroundExecutor) {
    let events = event_bus::new_bus(16);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Arc::new(Orchestrator::new(pool.clone(), events.clone(), work_queue.clone()));
    let executor = BackgroundExecutor::new(
        pool.clone(),
        work_queue.clone(),
        orchestrator,
        Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    (work_queue, executor)
}

struct ReleaseHarness {
    pool: sqlx::PgPool,
    _tmp: tempfile::TempDir,
    repo_dir: String,
    remote_dir: String,
    run_id: RunId,
    queue: WorkQueue,
    executor: BackgroundExecutor,
}

async fn setup_release_run(
    branch: &str,
    run_target: Option<&str>,
    cfg_override: Option<Option<(&str, &str)>>,
) -> ReleaseHarness {
    enable_release_side_effects();
    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let (repo_dir, remote_dir) = init_release_repo_on_branch(tmp.path(), branch);
    let artifact_root = tmp.path().join("artifacts");
    std::fs::create_dir_all(&artifact_root).unwrap();
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, &repo_dir, artifact_root.to_string_lossy().as_ref());
    if let Some(target) = run_target {
        run.target_branch = Some(target.into());
    }
    if let Some(cfg) = cfg_override {
        run.delivery_configuration_json = cfg.map(|(t, m)| {
            serde_json::to_string(&delivery_config(&repo_dir, t, m)).unwrap()
        });
    }
    configure_release_plan_paths(&mut run);
    runs::insert(&pool, &run).await.unwrap();
    let (queue, executor) = release_executor(&pool);
    ReleaseHarness { pool, _tmp: tmp, repo_dir, remote_dir, run_id, queue, executor }
}

async fn add_stage(pool: &sqlx::PgPool, run_id: RunId, stage: &str) -> StageExecutionId {
    let id = StageExecutionId::new();
    stages::insert(pool, &make_stage(id, run_id, stage)).await.unwrap();
    id
}

async fn enqueue_release_agent(
    queue: &WorkQueue,
    run_id: RunId,
    execution: StageExecutionId,
    stage: &str,
    total_tasks: u64,
) {
    queue
        .enqueue(
            db::work_item::WorkItemKind::InvokeAgent,
            Some(run_id),
            Some(stage.into()),
            serde_json::json!({
                "run_id": run_id.to_string(),
                "stage_id": stage,
                "stage_execution_id": execution.to_string(),
                "agent_id": stage,
                "provider": "claude",
                "model": "test",
                "effort": "low",
                "session_reuse_scope": null,
                "total_tasks": total_tasks,
            }),
        )
        .await
        .unwrap();
}

async fn persist_json_artifact<T: serde::Serialize>(
    pool: &sqlx::PgPool,
    run_id: RunId,
    stage_id: &str,
    agent_id: &str,
    artifact_root: &Path,
    name: &str,
    value: &T,
) {
    let file_path = artifact_root.join(format!("{name}.json"));
    std::fs::create_dir_all(artifact_root).unwrap();
    std::fs::write(&file_path, serde_json::to_string_pretty(value).unwrap()).unwrap();
    artifacts::insert(
        pool,
        &domain::artifact::Artifact {
            stage_id: stage_id.into(),
            agent_id: agent_id.into(),
            name: name.into(),
            contract_id: name.into(),
            file_path: file_path.to_string_lossy().into_owned(),
            provider: "system".into(),
            ..crate::test_records::test_artifact(run_id)
        },
    )
    .await
    .unwrap();
}

fn find_artifact<'a>(
    list: &'a [domain::artifact::Artifact],
    name: &str,
) -> &'a domain::artifact::Artifact {
    list.iter().rev().find(|a| a.name == name).unwrap_or_else(|| panic!("missing artifact {name}"))
}

fn read_receipt(path: &str) -> DeliveryReceipt {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn sample_manifest(files_changed: usize, insertions: usize, deletions: usize) -> ReleaseManifest {
    ReleaseManifest {
        commit_sha: "abc123".into(),
        branch: "release/test".into(),
        remote: "origin".into(),
        commit_message: "release commit".into(),
        files_changed,
        insertions,
        deletions,
        timestamp: Utc::now(),
    }
}

fn sample_git_receipt() -> GitPushReceipt {
    GitPushReceipt {
        commit_sha: "abc123".into(),
        branch: "release/test".into(),
        remote: "origin".into(),
        status: "success".into(),
        failure_reason: None,
        timestamp: Utc::now(),
    }
}

fn set_delivery_target(run: &mut Run, target: String) {
    let mut cfg: DeliveryConfiguration =
        serde_json::from_str(run.delivery_configuration_json.as_ref().unwrap()).unwrap();
    cfg.release_target_id = Some(target);
    run.delivery_configuration_json = Some(serde_json::to_string(&cfg).unwrap());
}

#[tokio::test]
async fn git_release_service_commits_and_pushes_to_expected_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo_dir, remote_dir) = init_release_repo(tmp.path());
    let service = GitReleaseService;
    let manifest = service.commit_changes(&repo_dir, "release/test", "release commit").await.unwrap();
    let receipt = service.push_commit(&repo_dir, "release/test").await.unwrap();
    assert_eq!((manifest.branch.as_str(), receipt.status.as_str(), receipt.branch.as_str()), ("release/test", "success", "release/test"));
    assert_eq!(receipt.commit_sha, manifest.commit_sha);
    assert!(!manifest.commit_sha.is_empty() && manifest.files_changed >= 1 && manifest.insertions >= 1);
    assert!(Path::new(&remote_dir).exists());
    assert_eq!(git_output(Path::new(&remote_dir), &["rev-parse", "refs/heads/release/test"]).trim(), manifest.commit_sha);
}

#[tokio::test]
async fn git_release_service_rejects_main_and_master_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let service = GitReleaseService;
    for (subdir, branch) in [(None, "main"), (Some("master"), "master")] {
        let root = subdir.map_or_else(|| tmp.path().to_path_buf(), |s| tmp.path().join(s));
        let (repo_dir, _remote) = init_release_repo_on_branch(&root, branch);
        let err = service.commit_changes(&repo_dir, branch, "release commit").await.expect_err("target must be rejected");
        assert!(err.to_string().contains(&format!("push target '{branch}' is not allowed")));
    }
}

#[tokio::test]
async fn connect_publish_and_metadata_only_receipt_rejection() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree_root = tmp.path().join("worktree");
    std::fs::create_dir_all(&worktree_root).unwrap();
    std::fs::write(worktree_root.join("artifact.txt"), "hello").unwrap();
    let root_str = worktree_root.to_string_lossy().into_owned();
    let cfg = delivery_config(&root_str, "release/test", "sandbox");
    let (git_receipt, manifest) = (sample_git_receipt(), sample_manifest(1, 1, 0));
    let service = ConnectPublishService;
    let bundle = service.build_archive(&root_str, &git_receipt, &manifest, &cfg).await.expect("safe mode archive");
    let receipt = service.upload_archive(&git_receipt, &bundle, &cfg).await.expect("safe mode upload");
    assert_eq!((receipt.release_target_id.as_str(), receipt.release_mode.as_str(), receipt.destination.as_str()), ("sandbox-target", "sandbox", "sandbox://sandbox-target"));
    assert!((receipt.status == "success" || receipt.status == "build_warning") && bundle.build_number == "abc123" && !bundle.checksum_sha256.is_empty());

    let mut run = make_run(RunId::new(), IdeaId::new(), &root_str, &root_str);
    run.base_revision = Some("base-rev".into());
    assert!(
        DeliveryReceiptBuilder::build_receipt(&run, &cfg, None, None, None, "Release idea", None).is_none(),
        "metadata-only receipt must not be synthesized"
    );
}

#[tokio::test]
async fn background_executor_routes_release_agents_natively() {
    let h = setup_release_run("release/test", None, None).await;
    let stage = add_stage(&h.pool, h.run_id, "commit_and_push_to_github").await;
    enqueue_release_agent(&h.queue, h.run_id, stage, "commit_and_push_to_github", 2).await;
    enqueue_release_agent(&h.queue, h.run_id, stage, "build_archive_and_push_connect", 2).await;

    assert!(process_due_item(&h.executor).await.unwrap());
    let after_git = artifacts::list_by_run(&h.pool, h.run_id).await.unwrap();
    assert!(find_artifact(&after_git, "release_manifest").file_path.ends_with(".chainworks/release/manifest.json"));
    assert!(find_artifact(&after_git, "git_push_receipt").file_path.ends_with(".chainworks/release/git-push.json"));
    assert!(!after_git.iter().any(|a| a.name == "delivery_receipt"));

    for _ in 0..3 {
        assert!(process_due_item(&h.executor).await.unwrap());
    }
    let final_artifacts = artifacts::list_by_run(&h.pool, h.run_id).await.unwrap();
    assert!(find_artifact(&final_artifacts, "release_bundle_manifest").file_path.ends_with(".chainworks/release/bundle.json"));
    assert!(find_artifact(&final_artifacts, "connect_upload_receipt").file_path.ends_with(".chainworks/release/connect-upload.json"));
    let delivery = find_artifact(&final_artifacts, "delivery_receipt");
    assert_eq!(delivery.format, ArtifactFormat::Json);
    assert!(delivery.file_path.ends_with(".chainworks/release/delivery-receipt.json"));
}

#[tokio::test]
async fn versioned_release_settles_receipts_and_native_bundle_with_one_local_receiver_update() {
    Box::pin(versioned_release_receipts(false)).await;
}

#[tokio::test]
async fn review_context_native_versioned_receipt_settles_with_immutable_system_snapshot() {
    Box::pin(versioned_release_receipts(true)).await;
}

async fn versioned_release_receipts(review_context_v1: bool) {
    use db::repos::workflow_outputs;
    use std::os::unix::fs::PermissionsExt;

    enable_release_side_effects();
    let pool = test_pool().await;
    let temp = tempfile::tempdir().unwrap();
    let (repo, remote) = init_release_repo(temp.path());
    versioned_release_pairs::install_build_fixture(&repo);
    let hook = Path::new(&remote).join("hooks/post-receive");
    std::fs::write(&hook, "#!/bin/sh\ncat >> p117-received-updates\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (idea, run_id, stage) = (make_idea(IdeaId::new()), RunId::new(), StageExecutionId::new());
    let artifact_root = temp.path().join("artifacts");
    std::fs::create_dir(&artifact_root).unwrap();
    let mut run = make_run(run_id, idea.id, &repo, artifact_root.to_str().unwrap());
    configure_release_plan_paths(&mut run);
    let delivery_generation = versioned_release_pairs::publish(
        &pool, run, &make_stage(stage, run_id, "state_11_manual_release"), &idea, review_context_v1,
    ).await;
    let hash = git_output(Path::new(&remote), &["rev-parse", "refs/heads/release/test"]).trim().to_owned();
    let updates = std::fs::read_to_string(Path::new(&remote).join("p117-received-updates")).unwrap();
    assert!(updates.lines().count() == 1 && updates.contains(&hash));
    for (name, generation) in [
        ("release_manifest", 1),
        ("git_push_receipt", 1),
        ("release_bundle_manifest", 2),
        ("connect_upload_receipt", 2),
        ("delivery_receipt", delivery_generation),
    ] {
        let record = workflow_outputs::read_at(&pool, run_id, name, delivery_generation).await.unwrap().unwrap();
        assert_eq!(record.generation, generation);
        assert_eq!(record.sha256, db::evidence_spool::sha256_hex(record.content.as_bytes()));
        if name == "delivery_receipt" {
            let body: serde_json::Value = serde_json::from_str(&record.content).unwrap();
            assert_eq!(body["release_result"]["commit_sha"], hash);
            let lane = &body["rollout_contract_readback"];
            assert_eq!((&lane["input_generation"], &lane["accepted_generation"]), (&serde_json::json!(record.base_generation), &serde_json::json!(generation)));
            if review_context_v1 {
                assert!(record.agent_execution_id.is_none());
                assert_eq!(body["review_context"], db::repos::review_context::readback_json(&pool, run_id).await.unwrap());
                let source = domain::review_context::SourceReference {
                    run_id,
                    name: name.into(),
                    producing_generation: generation,
                    source_sha256: record.sha256,
                };
                db::repos::review_source_access::authorize(
                    &pool,
                    &db::repos::review_source_access::Recipient::Principal {
                        run_id,
                        principal_id: "native-receipt-reader".into(),
                    },
                    &[source],
                )
                .await
                .unwrap();
            }
        }
    }
    let states: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT status, evidence_root FROM side_effects WHERE run_id = $1 ORDER BY created_at",
    )
    .bind(run_id.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(states, vec![("settled".into(), None); 4]);
    let indexed_receipts: Vec<String> = sqlx::query_scalar(
        "SELECT a.name FROM side_effect_settlements s JOIN artifacts a ON a.id=s.receipt_artifact_id
         JOIN side_effects e ON e.id=s.side_effect_id AND e.run_id=a.run_id
         WHERE a.run_id=$1 ORDER BY a.name",
    )
    .bind(run_id.to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(indexed_receipts, ["connect_upload_receipt", "git_push_receipt"]);
    let watchdog = engine::side_effects::DurableEffectCoordinator::new(pool.clone(), "test-watchdog".into());
    assert_eq!(watchdog.watchdog_pass().await.unwrap(), 0);
    sqlx::query("UPDATE side_effects SET observed_evidence_summary_json=
        (observed_evidence_summary_json::jsonb||jsonb_build_object('sha256','tampered'))::text
        WHERE run_id=$1 AND forge.field(observed_evidence_summary_json,'$.output_name')='git_push_receipt'")
        .bind(run_id.to_string()).execute(&pool).await.unwrap();
    assert_eq!(watchdog.watchdog_pass().await.unwrap(), 1);
    let unresolved: String = sqlx::query_scalar("SELECT status FROM side_effects
        WHERE run_id=$1 AND forge.field(observed_evidence_summary_json,'$.output_name')='git_push_receipt'")
        .bind(run_id.to_string()).fetch_one(&pool).await.unwrap();
    assert_eq!(unresolved, "needs_reconciliation");
    assert_eq!(std::fs::read_to_string(Path::new(&remote).join("p117-received-updates")).unwrap(), updates);
    assert!(!Path::new(&repo).join(".chainworks/release").exists() && !artifact_root.join("evidence").exists());
}

#[tokio::test]
async fn versioned_release_rejects_an_unsupported_target_before_git() {
    Box::pin(unsupported_target_before_git(false)).await;
}

#[tokio::test]
async fn versioned_split_release_rejects_an_unsupported_target_before_git() {
    Box::pin(unsupported_target_before_git(true)).await;
}

async fn unsupported_target_before_git(split_stages: bool) {
    enable_release_side_effects();
    let pool = test_pool().await;
    let temp = tempfile::tempdir().unwrap();
    let (repo, remote) = init_release_repo(temp.path());
    git(Path::new(&repo), &["branch", "main"]);
    let (idea, id, stage) = (make_idea(IdeaId::new()), RunId::new(), StageExecutionId::new());
    let mut run = make_run(id, idea.id, &repo, temp.path().to_str().unwrap());
    configure_release_plan_paths(&mut run);
    if split_stages {
        // Put the second task in a separate reachable stage in the frozen plan.
        let mut definition: serde_yaml::Value = serde_yaml::from_str(
            &std::fs::read_to_string(run.workflow_yaml_path.as_deref().unwrap()).unwrap(),
        )
        .unwrap();
        let states = definition["states"].as_mapping_mut().unwrap();
        let git = states.get_mut("state_11_manual_release").unwrap();
        let connect = git["run_after_approval"]["sequence"].as_sequence_mut().unwrap().pop().unwrap();
        let prior = git["transitions"].clone();
        git["transitions"][0]["to"] = "connect_after_git".into();
        states.insert(
            "connect_after_git".into(),
            serde_yaml::to_value(serde_json::json!({
                "label": "Connect", "owner": "build_archive_and_push_connect",
                "run":{"sequence":[connect]}, "transitions":prior
            }))
            .unwrap(),
        );
        let split = temp.path().join("split.yaml");
        std::fs::write(&split, serde_yaml::to_string(&definition).unwrap()).unwrap();
        run.workflow_yaml_path = Some(split.to_str().unwrap().into());
    }
    let admission = test_pool().await;
    ideas::insert(&admission, &idea).await.unwrap();
    let handler = engine::command_handler::CommandHandler::new(
        admission.clone(),
        event_bus::new_bus(8),
        WorkQueue::new(admission.clone()),
    );
    let command = domain::commands::Command::StartRun(domain::commands::StartRunCmd {
        idea_id: idea.id,
        workflow_id: run.workflow_id.clone(),
        workflow_title: run.workflow_title.clone(),
        workspace_root: repo.clone(),
        artifact_root: run.artifact_root.clone(),
        workflow_yaml_path: run.workflow_yaml_path.clone().unwrap(),
        agent_catalog_yaml_path: run.agent_catalog_yaml_path.clone().unwrap(),
        delivery_configuration_json: run.delivery_configuration_json.clone(),
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    });
    let outcome = Box::pin(handler.handle(command, domain::commands::CallerContext::test_fixture())).await.unwrap();
    let engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(blocked) = outcome.result else {
        panic!("run admission accepted an unsupported Connect target");
    };
    assert!(blocked.delivery_preflight.checks.iter().any(|c| c.id == "verified_connect_receiver" && !c.passed));
    assert!(blocked.delivery_preflight.checks.iter().all(|c| c.passed || c.id == "verified_connect_receiver"));
    let counts: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM runs), (SELECT count(*) FROM work_items)")
        .fetch_one(&admission)
        .await
        .unwrap();
    assert_eq!(counts, (0, 0));
    // Dispatch protects previously admitted snapshots with the same split.
    let executor = versioned_release_pairs::start(&pool, run, &make_stage(stage, id, "state_11_manual_release"), &idea, false).await;
    let err = process_until_publish_failure(&executor).await;
    assert!(err.to_string().contains("verified_receiver_unavailable"), "{err:#}");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM side_effects WHERE run_id=$1")
        .bind(id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(!Path::new(&remote).join("refs/heads/release/test").exists());
}

#[tokio::test]
async fn versioned_connect_builds_the_pushed_revision_after_the_checkout_changes() {
    enable_release_side_effects();
    let temp = tempfile::tempdir().unwrap();
    let pool = test_pool().await;
    let (repo, remote) = init_release_repo(temp.path());
    versioned_release_pairs::install_build_fixture(&repo);
    let project = Path::new(&repo).join("Fixture.xcodeproj/project.pbxproj");
    let definition = std::fs::read_to_string(&project)
        .unwrap()
        .replace(
            "buildPhases = (00000000000000000000000C);",
            "buildPhases = (00000000000000000000000C, 00000000000000000000000F);",
        )
        .replace(
            " objects = {",
            r#" objects = {
  00000000000000000000000F = {
   isa = PBXShellScriptBuildPhase;
   buildActionMask = 2147483647;
   files = ();
   outputPaths = ("$(CONFIGURATION_BUILD_DIR)/bundled-daemon-build-sha.txt");
   runOnlyForDeploymentPostprocessing = 0;
   shellPath = /bin/sh;
   shellScript = "sh stamp.sh";
  };"#,
        );
    std::fs::write(&project, definition).unwrap();
    // Match the Git identity read by the host application's embed phase.
    std::fs::write(Path::new(&repo).join("stamp.sh"), r#"
cd "$SRCROOT/Sources"
{ git rev-parse --short HEAD 2>/dev/null || echo dev; } > "$CONFIGURATION_BUILD_DIR/bundled-daemon-build-sha.txt"
"#).unwrap();
    let source = Path::new(&repo).join("Sources/main.c");
    let module = |marker: &str| format!("#include <stdio.h>\nint main(void) {{ puts(\"{marker}\"); return 0; }}\n");
    std::fs::write(&source, module("P117_ACCEPTED_REVISION")).unwrap();
    let (idea, id) = (make_idea(IdeaId::new()), RunId::new());
    let stage = make_stage(StageExecutionId::new(), id, "state_11_manual_release");
    let mut run = make_run(id, idea.id, &repo, temp.path().to_str().unwrap());
    configure_release_plan_paths(&mut run);
    let storage = temp.path().join("receiver");
    let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&storage, false);
    set_delivery_target(&mut run, receiver.target.clone());
    let executor = versioned_release_pairs::start(&pool, run, &stage, &idea, false).await;
    versioned_release_pairs::drive_to_generation(&pool, id, &executor, 1).await;
    assert_eq!(git_output(Path::new(&remote), &["show", "refs/heads/release/test:Sources/main.c"]), module("P117_ACCEPTED_REVISION"));
    std::fs::write(&source, module("P117_UPDATED_HEAD")).unwrap();
    git(Path::new(&repo), &["commit", "-am", "later revision"]);
    std::fs::write(&source, module("P117_UNSTAGED_BYTES")).unwrap();
    versioned_release_pairs::drive_to_generation(&pool, id, &executor, 2).await;
    let db = crate::pg_fixture::open(&format!("{}?mode=ro", storage.join("receiver.db").display())).await.unwrap();
    let upload: String = sqlx::query_scalar("SELECT upload_id FROM uploads").fetch_one(&db).await.unwrap();
    let executable = Command::new("/usr/bin/tar").arg("-xOf").arg(storage.join(&upload)).arg("./Fixture").output().unwrap();
    let stamp = Command::new("/usr/bin/tar").arg("-xOf").arg(storage.join(&upload)).arg("./bundled-daemon-build-sha.txt").output().unwrap();
    assert!(executable.status.success());
    assert!(stamp.status.success(), "Xcode phase did not write the stamp");
    assert_eq!(
        String::from_utf8(stamp.stdout).unwrap(),
        git_output(Path::new(&remote), &["rev-parse", "--short", "refs/heads/release/test"]),
        "Xcode phase must see the pushed HEAD in its own Git repository"
    );
    let bytes = String::from_utf8_lossy(&executable.stdout);
    assert!(bytes.contains("P117_ACCEPTED_REVISION"), "receiver executable must contain the marker from the pushed commit");
    assert!(!bytes.contains("P117_UPDATED_HEAD") && !bytes.contains("P117_UNSTAGED_BYTES"));
    assert_eq!(std::fs::read_to_string(source).unwrap(), module("P117_UNSTAGED_BYTES"));
}

#[tokio::test]
async fn versioned_connect_lost_acknowledgement_holds_without_another_upload() {
    verify_connect_lost_acknowledgement(false).await;
}

#[tokio::test]
#[ignore = "needs the versioned release fixtures and PostgreSQL gate fixes of P117"]
async fn versioned_connect_recovery_replaces_an_interim_decision() {
    verify_connect_lost_acknowledgement(true).await;
}

async fn verify_connect_lost_acknowledgement(interim: bool) {
    use db::repos::{side_effects, work_items, workflow_outputs};
    use engine::release::connect_recovery;

    enable_release_side_effects();
    let temp = tempfile::tempdir().unwrap();
    let db_url = format!("{}", temp.path().join("run.db").display());
    let pool = open_pool(&db_url).await;
    let (repo, _) = init_release_repo(temp.path());
    versioned_release_pairs::install_build_fixture(&repo);
    let (idea, run_id, stage) = (make_idea(IdeaId::new()), RunId::new(), StageExecutionId::new());
    let artifact_root = temp.path().join("artifacts");
    std::fs::create_dir(&artifact_root).unwrap();
    let mut run = make_run(run_id, idea.id, &repo, artifact_root.to_str().unwrap());
    configure_release_plan_paths(&mut run);
    let storage = temp.path().join("receiver");
    let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&storage, true);
    set_delivery_target(&mut run, receiver.target.clone());
    let executor = versioned_release_pairs::start(&pool, run, &make_stage(stage, run_id, "state_11_manual_release"), &idea, false).await;
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let _ = Box::pin(executor.process_next_item()).await.unwrap();
            let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM side_effects WHERE run_id=$1 AND effect_kind='connect_upload' AND status='needs_reconciliation')")
                .bind(run_id.to_string()).fetch_one(&pool).await.unwrap();
            if held { break; }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
    }).await.expect("receiver acceptance must leave a durable unknown-effect hold");
    let head = workflow_outputs::current_generation(&pool, run_id).await.unwrap();
    assert!(workflow_outputs::read_at(&pool, run_id, "connect_upload_receipt", head).await.unwrap().is_none());
    let (id, item): (String, String) = sqlx::query_as("SELECT e.id,w.id FROM side_effects e JOIN work_items w ON w.run_id=e.run_id AND forge.field(w.payload_json,'$.workflow_output_execution')=e.agent_execution_id WHERE e.effect_kind='connect_upload' AND e.run_id=$1 AND w.status='running'")
        .bind(run_id.to_string()).fetch_one(&pool).await.unwrap();
    drop(executor);
    pool.close().await;
    let pool = open_pool(&db_url).await;
    work_items::requeue_running_invoke_agent_on_startup(&pool, Utc::now(), "restart").await.unwrap();
    let item_status = |pool: sqlx::PgPool, item: String| async move {
        sqlx::query_scalar::<_, String>("SELECT status FROM work_items WHERE id=$1").bind(item).fetch_one(&pool).await.unwrap()
    };
    assert_eq!(item_status(pool.clone(), item.clone()).await, "running");
    assert_eq!(work_items::requeue_running_preclaimed_invoke_for_stage(&pool, run_id, stage, "state_11_manual_release").await.unwrap(), 0);
    // Duplicate transport delivery after restart: retain the original payload, ID
    // and grant, and submit that exact row to the normal worker claim path.
    sqlx::query("UPDATE work_items SET status='pending',scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1 AND status='running'")
        .bind(&item).execute(&pool).await.unwrap();
    let executor = versioned_release_pairs::restart(&pool);
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while item_status(pool.clone(), item.clone()).await == "pending" {
            let _ = Box::pin(executor.process_next_item()).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("worker must claim the original redelivered row");
    assert_eq!(item_status(pool.clone(), item.clone()).await, "running");
    let id = domain::side_effect::SideEffectId::from_str(&id);
    let effect = side_effects::find_by_id(&pool, &id).await.unwrap().unwrap();
    let request_id = uuid::Uuid::new_v4().to_string();
    let handler = engine::command_handler::CommandHandler::new(pool.clone(), event_bus::new_bus(8), WorkQueue::new(pool.clone()));
    let force = Box::pin(handler.handle(
        domain::commands::Command::ForceReconcileSideEffect(domain::commands::ForceReconcileSideEffectCmd {
            effect_id: id.to_string(),
            request_id: request_id.clone(),
            decision_json: serde_json::json!({"schema_version":"side_effect_decision_v1","decision":"manual_verified","operator_notes":"simulated operator observation"}).to_string(),
        }),
        domain::commands::CallerContext::mcp("operator", &domain::PrincipalClass::Operator, "side_effects.force_reconcile").with_request_id(request_id),
    )).await;
    assert!(
        force.err().is_some_and(|e| e.to_string().contains("effects.clear_after_manual_verification")),
        "force must preserve the Connect hold for verified settlement"
    );
    let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_native_release_holds WHERE run_id=$1)")
        .bind(run_id.to_string()).fetch_one(&pool).await.unwrap();
    assert!(held);
    let observed = crate::pg_fixture::open(&format!("{}?mode=ro", storage.join("receiver.db").display())).await.unwrap();
    let upload_id: String = sqlx::query_scalar("SELECT upload_id FROM uploads").fetch_one(&observed).await.unwrap();
    let stored = storage.join(upload_id);
    let bytes = std::fs::read(&stored).unwrap();
    std::fs::write(&stored, b"incomplete receiver artifact").unwrap();
    let unverified = connect_recovery::observe(&pool, &effect).await;
    assert_eq!(unverified.report["status"], "unavailable");
    let mut tx = db::writer::begin_repository_transaction(&pool, "test.release.recovery").await.unwrap();
    assert!(connect_recovery::clear_tx(&mut tx, &id, &unverified, &uuid::Uuid::new_v4().to_string(), "{}", "x", "test").await.is_err());
    tx.rollback().await.unwrap();
    assert_eq!(workflow_outputs::current_generation(&pool, run_id).await.unwrap(), head);
    std::fs::write(&stored, bytes).unwrap();
    if interim {
        for status in [domain::side_effect::SideEffectStatus::Conflict, domain::side_effect::SideEffectStatus::Unrecoverable] {
            let disposition = uuid::Uuid::new_v4().to_string();
            let applied = side_effects::apply_operator_disposition(&pool, &id, status, "mcp_operator", &disposition, "{}", "interim", "test", Utc::now()).await.unwrap();
            assert_eq!(applied, side_effects::DispositionOutcome::Applied);
        }
    }
    let check = connect_recovery::observe(&pool, &effect).await;
    assert_eq!(check.report["status"], "verified");
    let decision = serde_json::json!({"decision":"manual_verified","effect_id":id,"verified_upload_id":check.report["upload_id"]}).to_string();
    let hash = db::evidence_spool::sha256_hex(decision.as_bytes());
    let disposition = uuid::Uuid::new_v4().to_string();
    let mut tx = db::writer::begin_repository_transaction(&pool, "test.release.recovery").await.unwrap();
    let (applied, receipt) = connect_recovery::clear_tx(&mut tx, &id, &check, &disposition, &decision, &hash, "test").await.unwrap();
    assert!(applied);
    tx.commit().await.unwrap();
    assert_eq!(item_status(pool.clone(), item).await, "completed");
    let generation = receipt["generation"].as_i64().unwrap();
    let record = workflow_outputs::read_at(&pool, run_id, "delivery_receipt", generation).await.unwrap().unwrap();
    let body: serde_json::Value = serde_json::from_str(&record.content).unwrap();
    assert_eq!((&body["rollout_contract_readback"]["accepted_generation"], &body["rollout_contract_readback"]["input_generation"]), (&serde_json::json!(generation), &serde_json::json!(record.base_generation)));
    let original = record.content;
    let (requests, actions): (i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM requests),(SELECT COUNT(*) FROM uploads)").fetch_one(&observed).await.unwrap();
    assert_eq!((requests, actions), (1, 1));
    drop(receiver);
    pool.close().await;
    let pool = open_pool(&db_url).await;
    let settled = side_effects::find_by_id(&pool, &id).await.unwrap().unwrap();
    let check = connect_recovery::observe(&pool, &settled).await;
    let mut tx = db::writer::begin_repository_transaction(&pool, "test.release.recovery").await.unwrap();
    let (applied, replayed) = connect_recovery::clear_tx(&mut tx, &id, &check, &disposition, &decision, &hash, "test").await.unwrap();
    assert!(!applied && replayed == receipt);
    tx.commit().await.unwrap();
    assert_eq!(workflow_outputs::current_generation(&pool, run_id).await.unwrap(), generation);
    assert_eq!(workflow_outputs::read_at(&pool, run_id, "delivery_receipt", generation).await.unwrap().unwrap().content, original);
}

#[tokio::test]
async fn background_executor_release_uses_provisioned_run_branch_over_stale_delivery_config() {
    let h = setup_release_run("release/actual", Some("release/actual"), Some(Some(("release/stale-from-start", "sandbox")))).await;
    let stage = add_stage(&h.pool, h.run_id, "commit_and_push_to_github").await;
    enqueue_release_agent(&h.queue, h.run_id, stage, "commit_and_push_to_github", 1).await;
    assert!(process_due_item(&h.executor).await.unwrap());
    let persisted = artifacts::list_by_run(&h.pool, h.run_id).await.unwrap();
    let receipt: GitPushReceipt = serde_json::from_str(&std::fs::read_to_string(&find_artifact(&persisted, "git_push_receipt").file_path).unwrap()).unwrap();
    assert_eq!(receipt.branch, "release/actual");
    assert_eq!(git_output(Path::new(&h.remote_dir), &["rev-parse", "refs/heads/release/actual"]).trim(), receipt.commit_sha);
}

#[tokio::test]
async fn background_executor_persists_delivery_receipt_on_git_and_publish_failures() {
    // Git failure: main push target rejected before manifest/push receipts are written.
    let h = setup_release_run("main", Some("main"), Some(Some(("main", "sandbox")))).await;
    let stage = add_stage(&h.pool, h.run_id, "commit_and_push_to_github").await;
    enqueue_release_agent(&h.queue, h.run_id, stage, "commit_and_push_to_github", 1).await;
    let err = process_due_item(&h.executor).await.expect_err("git step should fail");
    assert!(err.to_string().contains("push target 'main' is not allowed"));
    let persisted = artifacts::list_by_run(&h.pool, h.run_id).await.unwrap();
    assert!(!persisted.iter().any(|a| a.name == "release_manifest" || a.name == "git_push_receipt"));
    let delivery = find_artifact(&persisted, "delivery_receipt");
    assert!(delivery.file_path.ends_with(".chainworks/release/delivery-receipt.json"));
    let res = read_receipt(&delivery.file_path).release_result.expect("release result");
    assert!(!res.succeeded && res.failure_stage.as_deref() == Some("git_commit") && res.commit_sha.is_none());

    // Publish failure: git succeeds, unsupported production release mode fails build_archive.
    let h = setup_release_run("release/test", None, Some(Some(("release/test", "production")))).await;
    let git_stage = add_stage(&h.pool, h.run_id, "commit_and_push_to_github").await;
    let pub_stage = add_stage(&h.pool, h.run_id, "build_archive_and_push_connect").await;
    enqueue_release_agent(&h.queue, h.run_id, git_stage, "commit_and_push_to_github", 1).await;
    enqueue_release_agent(&h.queue, h.run_id, pub_stage, "build_archive_and_push_connect", 1).await;
    assert!(process_until_publish_failure(&h.executor).await.to_string().contains("unsupported release mode"));
    let persisted = artifacts::list_by_run(&h.pool, h.run_id).await.unwrap();
    assert!(persisted.iter().any(|a| a.name == "release_manifest") && persisted.iter().any(|a| a.name == "git_push_receipt"));
    assert!(!persisted.iter().any(|a| a.name == "release_bundle_manifest" || a.name == "connect_upload_receipt"));
    let res = read_receipt(&find_artifact(&persisted, "delivery_receipt").file_path).release_result.expect("release result");
    assert!(!res.succeeded && res.failure_stage.as_deref() == Some("build_archive") && res.branch.as_deref() == Some("release/test") && res.commit_sha.is_some());
}

#[tokio::test]
async fn advance_run_backfills_delivery_receipt_only_with_release_lineage() {
    for (status, with_lineage) in [(RunStatus::Completed, true), (RunStatus::Blocked, false)] {
        let pool = test_pool().await;
        let tmp = tempfile::tempdir().unwrap();
        let (artifact_root, workspace_root) = (tmp.path().join("artifacts"), tmp.path().join("workspace"));
        std::fs::create_dir_all(&artifact_root).unwrap();
        std::fs::create_dir_all(&workspace_root).unwrap();
        let (idea_id, run_id) = (IdeaId::new(), RunId::new());
        ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
        let mut run = make_run(run_id, idea_id, workspace_root.to_string_lossy().as_ref(), artifact_root.to_string_lossy().as_ref());
        run.status = status;
        run.current_state = Some("state_12_finalization".into());
        runs::insert(&pool, &run).await.unwrap();
        if with_lineage {
            persist_json_artifact(&pool, run_id, "commit_and_push_to_github", "commit_and_push_to_github", &artifact_root, "release_manifest", &sample_manifest(2, 10, 1)).await;
            persist_json_artifact(&pool, run_id, "commit_and_push_to_github", "commit_and_push_to_github", &artifact_root, "git_push_receipt", &sample_git_receipt()).await;
            persist_json_artifact(
                &pool, run_id, "build_archive_and_push_connect", "build_archive_and_push_connect", &artifact_root, "release_bundle_manifest",
                &ReleaseBundleManifest {
                    bundle_identifier: "com.chainworks.forge.sandbox".into(),
                    bundle_version: "1.0.0".into(),
                    build_number: "abc123".into(),
                    archive_path: Some(artifact_root.join("app.xcarchive").to_string_lossy().into_owned()),
                    checksum_sha256: "deadbeef".into(),
                    size_bytes: 12345,
                    timestamp: Utc::now(),
                },
            ).await;
            persist_json_artifact(
                &pool, run_id, "build_archive_and_push_connect", "build_archive_and_push_connect", &artifact_root, "connect_upload_receipt",
                &ConnectUploadReceipt {
                    artifact_id: "artifact-123".into(),
                    destination: "sandbox://sandbox-target".into(),
                    release_target_id: "sandbox-target".into(),
                    release_mode: "sandbox".into(),
                    status: "success".into(),
                    failure_reason: None,
                    timestamp: Utc::now(),
                },
            ).await;
        }
        let (work_queue, executor) = release_executor(&pool);
        work_queue.enqueue(db::work_item::WorkItemKind::AdvanceRun, Some(run_id), None, serde_json::json!({ "run_id": run_id.to_string() })).await.unwrap();
        assert!(process_due_item(&executor).await.unwrap());
        let final_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
        if with_lineage {
            let res = read_receipt(&find_artifact(&final_artifacts, "delivery_receipt").file_path).release_result.unwrap();
            assert!(res.succeeded && res.commit_sha.as_deref() == Some("abc123"));
        } else {
            assert!(!final_artifacts.iter().any(|a| a.name == "delivery_receipt"));
        }
    }
}

#[tokio::test]
async fn background_executor_fails_closed_without_delivery_config_and_preserves_existing_receipt() {
    let h = setup_release_run("release/test", None, Some(None)).await;
    let stage = add_stage(&h.pool, h.run_id, "commit_and_push_to_github").await;
    enqueue_release_agent(&h.queue, h.run_id, stage, "commit_and_push_to_github", 1).await;
    let err = process_due_item(&h.executor).await.expect_err("missing delivery config must fail closed");
    assert!(err.to_string().contains("Release agent requires delivery_configuration_json"));
    let persisted = artifacts::list_by_run(&h.pool, h.run_id).await.unwrap();
    assert!(!persisted.iter().any(|a| matches!(a.name.as_str(), "delivery_receipt" | "release_manifest" | "git_push_receipt")));
    let executions = agent_executions::find_by_stage(&h.pool, stage).await.unwrap();
    let execution = executions.iter().find(|e| e.agent_id == "commit_and_push_to_github").expect("release invoke should create agent execution truth");
    assert!(execution.status == AgentStatus::Failed && execution.completed_at.is_some());

    // Preexisting delivery receipt must not be overwritten when publish fails.
    let h = setup_release_run("release/test", None, Some(Some(("release/test", "production")))).await;
    let git_stage = add_stage(&h.pool, h.run_id, "commit_and_push_to_github").await;
    let pub_stage = add_stage(&h.pool, h.run_id, "build_archive_and_push_connect").await;
    enqueue_release_agent(&h.queue, h.run_id, git_stage, "commit_and_push_to_github", 1).await;
    enqueue_release_agent(&h.queue, h.run_id, pub_stage, "build_archive_and_push_connect", 1).await;
    assert!(process_due_item(&h.executor).await.unwrap());
    let receipt_path = Path::new(&h.repo_dir).join(".chainworks/release/delivery-receipt.json");
    std::fs::create_dir_all(receipt_path.parent().unwrap()).unwrap();
    let sentinel_receipt = DeliveryReceipt {
        carry_forward: Default::default(),
        run_id: h.run_id.to_string(),
        workflow_id: "wf-release".into(),
        idea_title: "Sentinel".into(),
        delivery_config: delivery_config(&h.repo_dir, "release/test", "sandbox"),
        worktree_root: h.repo_dir.clone(),
        base_revision: Some("sentinel-base".into()),
        release_result: Some(ReleaseResultSummary {
            commit_sha: Some("sentinel-sha".into()),
            branch: Some("release/test".into()),
            remote: Some("origin".into()),
            files_changed: Some(1),
            succeeded: false,
            failure_stage: Some("sentinel".into()),
            failure_reason: Some("keep me".into()),
        }),
        rollout_contract_readback: None,
        p080_reconciliation: None,
        review_context: None,
        implementation_review_status: Some("sentinel".into()),
        timestamp: Utc::now(),
    };
    let sentinel_json = serde_json::to_string_pretty(&sentinel_receipt).unwrap();
    std::fs::write(&receipt_path, &sentinel_json).unwrap();
    artifacts::insert(
        &h.pool,
        &domain::artifact::Artifact {
            stage_id: "state_11_manual_release".into(),
            agent_id: "system_delivery".into(),
            name: "delivery_receipt".into(),
            contract_id: "delivery_receipt".into(),
            file_path: receipt_path.to_string_lossy().into_owned(),
            provider: "system".into(),
            ..crate::test_records::test_artifact(h.run_id)
        },
    )
    .await
    .unwrap();
    assert!(process_until_publish_failure(&h.executor).await.to_string().contains("unsupported release mode"));
    let persisted = artifacts::list_by_run(&h.pool, h.run_id).await.unwrap();
    assert_eq!(persisted.iter().filter(|a| a.name == "delivery_receipt").count(), 1);
    assert_eq!(std::fs::read_to_string(&receipt_path).unwrap(), sentinel_json);
}

#[tokio::test]
async fn versioned_settled_archive_is_available_for_first_upload_after_restart() -> anyhow::Result<()> {
    // Give this test its own daemon scratch tree so losing it cannot affect another test.
    let Ok(parent) = std::env::var("P117_ARCHIVE_RESTART_FIXTURE") else {
        let fixture = tempfile::tempdir()?;
        let scratch = fixture.path().join("first-daemon-scratch");
        std::fs::create_dir(&scratch)?;
        let result = Command::new(std::env::current_exe()?)
            .args(["--exact", "versioned_settled_archive_is_available_for_first_upload_after_restart", "--nocapture"])
            .env("P117_ARCHIVE_RESTART_FIXTURE", fixture.path())
            .env("TMPDIR", &scratch)
            .output()?;
        anyhow::ensure!(
            result.status.success(),
            "archive restart child failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return Ok(());
    };
    enable_release_side_effects();
    let temp = tempfile::tempdir_in(&parent)?;
    let url = format!("{}", temp.path().join("release.db").display());
    let pool = open_pool(&url).await;
    let (repo, _) = init_release_repo(temp.path());
    versioned_release_pairs::install_build_fixture(&repo);
    let (id, idea) = (RunId::new(), make_idea(IdeaId::new()));
    let stage = make_stage(StageExecutionId::new(), id, "state_11_manual_release");
    let artifacts = temp.path().join("run-artifacts");
    std::fs::create_dir(&artifacts)?;
    let mut run = make_run(id, idea.id, &repo, artifacts.to_str().unwrap());
    configure_release_plan_paths(&mut run);
    let unused_port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    set_delivery_target(&mut run, format!("http://127.0.0.1:{unused_port}/upload"));
    let mut cfg: DeliveryConfiguration = serde_json::from_str(run.delivery_configuration_json.as_ref().unwrap())?;
    let executor = versioned_release_pairs::start(&pool, run, &stage, &idea, false).await;
    let error = process_until_publish_failure(&executor).await;
    assert!(format!("{error:#}").contains("connect receiver unavailable"), "{error:#}");
    let archive: String = sqlx::query_scalar("SELECT forge.field(forge.field(observed_evidence_summary_json,'$.content'),'$.archive_path')
        FROM side_effects WHERE run_id=$1 AND effect_kind='build_archive' AND status='settled'")
        .bind(id.to_string()).fetch_one(&pool).await?;
    let archive = Path::new(&archive);
    assert!(archive.starts_with(&artifacts), "settled archive must have durable run ownership: {}", archive.display());
    drop(executor);
    pool.close().await;
    let scratch = Path::new(&parent).join("first-daemon-scratch");
    assert_eq!(std::env::temp_dir(), scratch);
    std::fs::remove_dir_all(&scratch)?;
    std::fs::create_dir(&scratch)?;
    assert!(archive.is_file());
    let pool = open_pool(&url).await;
    let storage = temp.path().join("receiver");
    let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&storage, false);
    cfg.release_target_id = Some(receiver.target.clone());
    sqlx::query("UPDATE runs SET status='running',current_state=$1,delivery_configuration_json=$2 WHERE id=$3")
        .bind(&stage.stage_id).bind(serde_json::to_string(&cfg)?).bind(id.to_string()).execute(&pool).await?;
    let retry = make_stage(StageExecutionId::new(), id, &stage.stage_id);
    stages::insert(&pool, &retry).await?;
    let key = "restart-before-first-post".to_string();
    WorkQueue::new(pool.clone()).enqueue_with_id(
        key.clone(), db::work_item::WorkItemKind::InvokeAgent, Some(id), Some(retry.stage_id.clone()),
        serde_json::json!({
            "run_id":id,"stage_id":retry.stage_id,"stage_execution_id":retry.id,"agent_id":"build_archive_and_push_connect",
            "task_name":"build_and_distribute","task_inputs":["release_manifest","git_push_receipt"],
            "task_outputs":["release_bundle_manifest","connect_upload_receipt"],"task_index":1,"total_tasks":2,
            "provider":"claude","model":"test","effort":"low","session_reuse_scope":null
        }),
    ).await?;
    sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE id=$1").bind(key).execute(&pool).await?;
    let executor = versioned_release_pairs::restart(&pool);
    versioned_release_pairs::drive_to_generation(&pool, id, &executor, 2).await;
    let counts: (i64, i64) = sqlx::query_as("SELECT count(*) FILTER(WHERE effect_kind='build_archive'),count(*) FILTER(WHERE effect_kind='connect_upload')
        FROM side_effects WHERE run_id=$1 AND status='settled'").bind(id.to_string()).fetch_one(&pool).await?;
    assert_eq!(counts, (1, 1));
    Ok(())
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;
