#[path = "p039_fixture/repository.rs"]
#[allow(dead_code)]
mod repository;
use engine::run_carry_forward::preview as preview_types;
use repository::git_output as git;

use anyhow::Result;
use async_trait::async_trait;
use db::repos::run_continuations::{self as continuations, Continuation, Reservation};
use domain::run_carry_forward::ContentDigest;
use engine::run_carry_forward::{
    MaterializationReceiptV1, PreparationContext, PreparationFinalizer, PreparationJob,
    PreparationLane, PreparationObserver, PreparedManifest, PreviewOptions, WorkspacePlanner,
    WorkspacePreview,
};
use sqlx::PgPool;
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    time::Duration,
};
use tokio::sync::Notify;
use uuid::Uuid;

async fn open_pool(path: &Path) -> PgPool {
    repository::open_pool(path).await.0
}

struct Fixture {
    root: tempfile::TempDir,
    pool: PgPool,
    preview: Arc<WorkspacePreview>,
}

impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "-b", "main"]);
        git(&source, &["config", "user.name", "P039 Worker"]);
        git(&source, &["config", "user.email", "worker@example.invalid"]);
        fs::write(source.join("code.txt"), "original\n").unwrap();
        git(&source, &["add", "."]);
        git(&source, &["commit", "-m", "fixture"]);
        fs::write(source.join("code.txt"), "dirty bytes\n").unwrap();
        let preview = Arc::new(
            WorkspacePlanner::preview(&source, PreviewOptions::default())
                .await
                .unwrap(),
        );
        let pool = open_pool(&root.path().join("fixture.db")).await;
        Self {
            root,
            pool,
            preview,
        }
    }

    fn op_dir(&self, op: &Continuation) -> std::path::PathBuf {
        self.root.path().join(&op.operation_id)
    }

    async fn reserve(&self) -> Result<Continuation> {
        let (idea, source) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        sqlx::query(
            "INSERT INTO ideas(id,title,body,created_at) VALUES (?,'Worker','Body','2026-09-20')",
        )
        .bind(&idea)
        .execute(&self.pool)
        .await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES (?,?,'blocked','workflow','Workflow','/fixture','/meta','2026-09-20')").bind(&source).bind(&idea).execute(&self.pool).await?;
        continuations::reserve(
            &self.pool,
            &Reservation {
                source_run_id: source,
                caller_fingerprint: "worker-test".into(),
                caller_request_id: Uuid::new_v4().to_string(),
                intent_sha256: "a".repeat(64),
                plan_ref: "plan.json".into(),
                plan_sha256: "b".repeat(64),
                target_ref: "target.json".into(),
                source_witness_sha256: self
                    .preview
                    .digest()
                    .as_str()
                    .strip_prefix("sha256:")
                    .unwrap()
                    .into(),
                reason: "fixture".into(),
            },
        )
        .await
    }

    fn job(&self, op: &Continuation) -> PreparationJob {
        PreparationJob::new(
            Uuid::parse_str(&op.operation_id).unwrap(),
            self.preview.clone(),
            self.root.path().to_path_buf(),
            Arc::new(FixtureFinalizer),
        )
    }

    async fn pause_preparation(
        &self,
        op: &Continuation,
        checkpoint: &'static str,
    ) -> (
        PreparationLane,
        Arc<Pause>,
        engine::run_carry_forward::PreparationTicket,
    ) {
        let lane = PreparationLane::new(self.pool.clone());
        let pause = Pause::at(checkpoint);
        let ticket = lane
            .try_submit(self.job(op).with_observer(pause.clone()))
            .unwrap();
        pause.reached().await;
        (lane, pause, ticket)
    }

    async fn read(&self, op: &Continuation) -> Continuation {
        continuations::find(&self.pool, &op.operation_id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn step_status(&self, op: &Continuation, step_key: &str) -> String {
        pg_test_support::scalar!(
            &self.pool,
            "SELECT status FROM run_continuation_steps WHERE operation_id=? AND step_key=?",
            &op.operation_id,
            step_key
        )
    }

    async fn work_row(&self, op: &Continuation) -> (String, i64) {
        sqlx::query_as("SELECT status,attempt_count FROM work_items WHERE kind='prepare_run_continuation' AND json_extract(payload_json,'$.operation_id')=?")
            .bind(&op.operation_id).fetch_one(&self.pool).await.unwrap()
    }

    async fn assert_source_guarded(&self, op: &Continuation) {
        assert!(
            continuations::check_source_guard(&self.pool, &op.source_run_id)
                .await
                .is_err()
        );
    }

    async fn begin_abort(&self, op: &Continuation) {
        let v = self.read(op).await.version;
        continuations::begin_abort(&self.pool, &op.operation_id, v)
            .await
            .unwrap();
    }

    async fn run_custom_finalizer(
        &self,
        op: &Continuation,
        finalizer: Arc<dyn PreparationFinalizer>,
        observer: Option<Arc<dyn PreparationObserver>>,
    ) -> Result<Continuation> {
        let lane = PreparationLane::new(self.pool.clone());
        let mut job = PreparationJob::new(
            Uuid::parse_str(&op.operation_id).unwrap(),
            self.preview.clone(),
            self.root.path().to_path_buf(),
            finalizer,
        );
        if let Some(obs) = observer {
            job = job.with_observer(obs);
        }
        let result = lane.try_submit(job).unwrap().wait().await;
        lane.shutdown().await.unwrap();
        result
    }

    async fn run_job(&self, op: &Continuation) -> Result<Continuation> {
        self.run_custom_finalizer(op, Arc::new(FixtureFinalizer), None)
            .await
    }

    async fn expired_reservation(&self) -> Continuation {
        let (idea, source, id) = (
            Uuid::new_v4().to_string(),
            Uuid::new_v4().to_string(),
            Uuid::new_v4().to_string(),
        );
        pg_test_support::execute!(
            &self.pool,
            "INSERT INTO ideas(id,title,body,created_at) VALUES (?,'Expired','Body','2020-01-01')",
            &idea
        );
        pg_test_support::execute!(&self.pool, "INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES (?,?,'blocked','workflow','Workflow','/fixture','/meta','2020-01-01')", &source, &idea);
        pg_test_support::execute!(&self.pool, "INSERT INTO command_journal(id,command_type,payload_json,created_at) VALUES (?,'ContinueBlocked','{}','2020-01-01')", &id);
        pg_test_support::execute!(&self.pool, "INSERT INTO run_continuations(operation_id,source_run_id,idea_id,reserved_successor_run_id,caller_fingerprint,caller_request_id,intent_sha256,profile,plan_ref,plan_sha256,target_ref,source_witness_sha256,journal_id,created_at,updated_at,deadline_at) VALUES (?,?,?,?,'fixture',?,?,'implementation_restart_v1','plan',?,'target',?,?,'2020-01-01T00:00:00Z','2020-01-01T00:00:00Z','2020-01-01T00:15:00Z')", &id, &source, &idea, Uuid::new_v4().to_string(), &id, "a".repeat(64), "b".repeat(64), "c".repeat(64), &id);
        pg_test_support::execute!(&self.pool, "INSERT INTO run_execution_fences(source_run_id,operation_id,generation,disposition,created_at) VALUES (?,?,1,'reserved','2020-01-01T00:00:00Z')", &source, &id);
        pg_test_support::execute!(&self.pool, "INSERT INTO work_items(id,kind,payload_json,created_at,scheduled_at) VALUES (?,'prepare_run_continuation',?,'2020-01-01T00:00:00Z','2020-01-01T00:00:00Z')", Uuid::new_v4().to_string(), serde_json::json!({"operation_id":id,"generation":1}).to_string());
        continuations::find(&self.pool, &id).await.unwrap().unwrap()
    }
}

struct FixtureFinalizer;

#[async_trait]
impl PreparationFinalizer for FixtureFinalizer {
    async fn finalize(
        &self,
        context: &PreparationContext,
        workspace: &MaterializationReceiptV1,
    ) -> Result<PreparedManifest> {
        context
            .publish_file(
                &workspace.operation_root,
                "proposal.md",
                b"Selected proposal\n",
            )
            .await?;
        context
            .publish_file(
                &workspace.operation_root,
                "target.json",
                b"{\"entry\":\"fresh_review\"}",
            )
            .await?;
        let preserved_bytes = retained_files(&workspace.preservation_root.join("workspace"))
            .values()
            .map(|b| b.len() as u64)
            .sum::<u64>()
            + ["index", "staged.patch", "unstaged.patch"]
                .into_iter()
                .map(|n| {
                    fs::metadata(workspace.preservation_root.join(n))
                        .unwrap()
                        .len()
                })
                .sum::<u64>()
            + b"Selected proposal\n".len() as u64;
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": "run_carry_forward_manifest_v1", "operation_id": workspace.operation_id,
            "preserved_bytes": preserved_bytes,
            "workspace": workspace, "selected_inputs": [{"path":"proposal.md", "sha256":ContentDigest::of(b"Selected proposal\n")}],
            "compiled_target": {"path":"target.json", "sha256":ContentDigest::of(b"{\"entry\":\"fresh_review\"}")},
        }))?;
        context
            .publish_file(&workspace.operation_root, "complete-manifest.json", &bytes)
            .await?;
        Ok(PreparedManifest {
            manifest_ref: workspace.operation_root.join("complete-manifest.json"),
            manifest_sha256: ContentDigest::of(&bytes),
        })
    }
}

struct Pause {
    label: &'static str,
    reached: Notify,
    released: Mutex<bool>,
    release: Condvar,
}

struct CrashCheckpoint {
    pool: PgPool,
    operation: String,
    label: &'static str,
    step: &'static str,
    reached: AtomicBool,
}

#[async_trait]
impl PreparationObserver for CrashCheckpoint {
    async fn before_effect(&self, label: &str) -> Result<()> {
        if label == self.label {
            let (status, intent, destination): (String, String, String) = sqlx::query_as("SELECT status,intent_json,destination_identity FROM run_continuation_steps WHERE operation_id=? AND step_key=?")
                .bind(&self.operation).bind(self.step).fetch_one(&self.pool).await?;
            assert_eq!(status, "dispatching", "intent must precede {label}");
            assert!(
                serde_json::from_str::<serde_json::Value>(&intent)?.is_object()
                    && !destination.is_empty()
            );
            self.reached.store(true, Ordering::SeqCst);
            continuations::recover_preparations(&self.pool).await?;
        }
        Ok(())
    }
}

fn retained_files(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    fn walk(
        root: &Path,
        relative: &Path,
        result: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
    ) {
        for item in fs::read_dir(root.join(relative)).unwrap() {
            let item = item.unwrap();
            let path = relative.join(item.file_name());
            if item.file_type().unwrap().is_dir() {
                walk(root, &path, result);
            } else if item.file_type().unwrap().is_symlink() {
                result.insert(
                    path,
                    fs::read_link(item.path())
                        .unwrap()
                        .as_os_str()
                        .as_encoded_bytes()
                        .to_vec(),
                );
            } else {
                result.insert(path, fs::read(item.path()).unwrap());
            }
        }
    }
    let mut result = std::collections::BTreeMap::new();
    if root.exists() {
        walk(root, Path::new(""), &mut result);
    }
    result
}

#[tokio::test]
async fn every_git_copy_and_manifest_boundary_retains_evidence_and_never_replays_after_restart() {
    for (label, step) in [
        (
            "published:complete-manifest.json",
            "selected_inputs_and_target",
        ),
        ("copy_done:archive:code.txt", "preservation"),
        ("copy_done:checkout:code.txt", "workspace_overlay"),
        ("copy:link", "preservation"),
        ("copy_done:archive:link.txt", "preservation"),
        ("copy_done:checkout:link.txt", "workspace_overlay"),
        ("publish:owner.json", "preservation"),
        ("published:owner.json", "preservation"),
        ("publish:manifest.json", "preservation"),
        ("publish_ready:manifest.json", "preservation"),
        ("published:manifest.json", "preservation"),
        ("copy:archive:code.txt", "preservation"),
        ("git:worktree_add", "git_worktree"),
        ("git:worktree_added", "git_worktree"),
        ("git:read_tree", "git_index"),
        ("git:read_tree_completed", "git_index"),
        ("copy:checkout:code.txt", "workspace_overlay"),
        ("publish:verified-receipt.json", "workspace_receipt"),
        ("publish_ready:verified-receipt.json", "workspace_receipt"),
        ("published:verified-receipt.json", "workspace_receipt"),
        (
            "publish:complete-manifest.json",
            "selected_inputs_and_target",
        ),
        (
            "publish_ready:complete-manifest.json",
            "selected_inputs_and_target",
        ),
    ] {
        let mut f = Fixture::new().await;
        std::os::unix::fs::symlink("code.txt", f.preview.source().join("link.txt")).unwrap();
        f.preview = Arc::new(
            WorkspacePlanner::preview(f.preview.source(), PreviewOptions::default())
                .await
                .unwrap(),
        );
        let op = f.reserve().await.unwrap();
        let source_index = fs::read(f.preview.source().join(".git/index")).unwrap();
        let observer = Arc::new(CrashCheckpoint {
            pool: f.pool.clone(),
            operation: op.operation_id.clone(),
            label,
            step,
            reached: AtomicBool::new(false),
        });
        let result = f
            .run_custom_finalizer(&op, Arc::new(FixtureFinalizer), Some(observer.clone()))
            .await;
        assert!(
            observer.reached.load(Ordering::SeqCst),
            "missing checkpoint {label}"
        );
        assert!(result.is_err(), "stale worker published after {label}");
        let held = f.read(&op).await;
        assert_eq!(held.phase, "needs_reconciliation");
        assert!(held.worker_claimed);
        assert_eq!(held.generation, op.generation + 1);
        assert!(held.manifest_ref.is_none());
        assert_eq!(
            fs::read(f.preview.source().join(".git/index")).unwrap(),
            source_index
        );
        assert_eq!(
            fs::read(f.preview.source().join("code.txt")).unwrap(),
            b"dirty bytes\n"
        );
        let root = f.op_dir(&op);
        let evidence = retained_files(&root);
        let branch = format!("carry-forward-{}", op.operation_id);
        let pin = git(f.preview.source(), &["branch", "--list", &branch]);
        f.pool.close().await;
        let reopened = open_pool(&f.root.path().join("fixture.db")).await;
        let restart = PreparationLane::new(reopened.clone());
        assert!(restart
            .try_submit(f.job(&op))
            .unwrap()
            .wait()
            .await
            .is_err());
        restart.shutdown().await.unwrap();
        assert_eq!(retained_files(&root), evidence, "{label}");
        assert_eq!(git(f.preview.source(), &["branch", "--list", &branch]), pin);
        assert_eq!(
            pg_test_support::scalar!(String; &reopened, "SELECT status FROM run_continuation_steps WHERE operation_id=? AND step_key=?", &op.operation_id, step),
            "unknown"
        );
        assert_eq!(
            pg_test_support::scalar!(i64; &reopened, "SELECT attempt_count FROM work_items WHERE kind='prepare_run_continuation' AND json_extract(payload_json,'$.operation_id')=?", &op.operation_id),
            1
        );
        assert!(
            continuations::check_source_guard(&reopened, &op.source_run_id)
                .await
                .is_err()
        );
        reopened.close().await;
    }
}

impl Pause {
    fn at(label: &'static str) -> Arc<Self> {
        Arc::new(Self {
            label,
            reached: Notify::new(),
            released: Mutex::new(false),
            release: Condvar::new(),
        })
    }
    async fn reached(&self) {
        tokio::time::timeout(Duration::from_secs(10), self.reached.notified())
            .await
            .expect("worker reached barrier");
    }
    fn resume(&self) {
        *self.released.lock().unwrap() = true;
        self.release.notify_all();
    }
}

#[async_trait]
impl PreparationObserver for Pause {
    async fn before_effect(&self, label: &str) -> Result<()> {
        if label == self.label {
            self.reached.notify_one();
            let (released, _) = self
                .release
                .wait_timeout_while(
                    self.released.lock().unwrap(),
                    Duration::from_secs(10),
                    |v| !*v,
                )
                .unwrap();
            anyhow::ensure!(
                *released,
                "copy barrier timed out: blocking work stalled executor"
            );
        }
        Ok(())
    }
}

#[tokio::test]
async fn complete_manifest_is_required_before_prepared() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    let prepared = f.run_job(&op).await.unwrap();
    assert_eq!(prepared.phase, "prepared");
    assert!(prepared
        .manifest_ref
        .unwrap()
        .ends_with("complete-manifest.json"));
}

struct WorkspaceOnlyFinalizer;

#[async_trait]
impl PreparationFinalizer for WorkspaceOnlyFinalizer {
    async fn finalize(
        &self,
        _: &PreparationContext,
        workspace: &MaterializationReceiptV1,
    ) -> Result<PreparedManifest> {
        let path = workspace.operation_root.join("verified-receipt.json");
        Ok(PreparedManifest {
            manifest_sha256: ContentDigest::of(&fs::read(&path)?),
            manifest_ref: path,
        })
    }
}

#[tokio::test]
async fn workspace_only_receipt_cannot_be_promoted_by_finalizer() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    let err = f
        .run_custom_finalizer(&op, Arc::new(WorkspaceOnlyFinalizer), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("complete_manifest_required"));
    let held = f.read(&op).await;
    assert_eq!(held.phase, "needs_reconciliation");
    assert!(held.manifest_ref.is_none());
}

#[tokio::test]
async fn abort_after_finalizer_wait_cannot_publish_manifest_or_prepared() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    let (lane, pause, ticket) = f
        .pause_preparation(&op, "publish_ready:complete-manifest.json")
        .await;
    f.begin_abort(&op).await;
    pause.resume();
    assert!(ticket.wait().await.is_err());
    lane.shutdown().await.unwrap();
    let held = f.read(&op).await;
    assert_eq!(held.phase, "aborting");
    assert!(held.manifest_ref.is_none());
    assert!(!f.op_dir(&op).join("complete-manifest.json").exists());
    assert_eq!(
        fs::read(f.op_dir(&op).join("proposal.md")).unwrap(),
        b"Selected proposal\n"
    );
}

#[tokio::test]
async fn crash_after_real_git_effect_retains_pin_and_unknown_without_replay() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    let (lane, pause, ticket) = f.pause_preparation(&op, "git:worktree_added").await;
    let branch = format!("carry-forward-{}", op.operation_id);
    assert!(!git(f.preview.source(), &["branch", "--list", &branch]).is_empty());
    continuations::recover_preparations(&f.pool).await.unwrap();
    pause.resume();
    assert!(ticket.wait().await.is_err());
    lane.shutdown().await.unwrap();
    assert!(f.run_job(&op).await.is_err());
    assert!(!git(f.preview.source(), &["branch", "--list", &branch]).is_empty());
    assert_eq!(f.work_row(&op).await.1, 1);
    assert_eq!(f.step_status(&op, "git_worktree").await, "unknown");
    assert!(f.read(&op).await.manifest_ref.is_none());
}

#[tokio::test]
async fn cooperative_cancellation_does_not_release_source_or_allow_next_effect() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    let (lane, pause, ticket) = f.pause_preparation(&op, "copy:archive:code.txt").await;
    ticket.cancel();
    pause.resume();
    assert!(ticket
        .wait()
        .await
        .unwrap_err()
        .to_string()
        .contains("continuation_worker_cancelled"));
    lane.shutdown().await.unwrap();
    let held = f.read(&op).await;
    assert_eq!(held.phase, "needs_reconciliation");
    assert!(!held.worker_claimed);
    assert!(!f
        .op_dir(&op)
        .join("preservation/workspace/code.txt")
        .exists());
    f.assert_source_guarded(&op).await;
}

struct UnknownFinalizer;

#[async_trait]
impl PreparationFinalizer for UnknownFinalizer {
    async fn finalize(
        &self,
        context: &PreparationContext,
        workspace: &MaterializationReceiptV1,
    ) -> Result<PreparedManifest> {
        context
            .publish_file(
                &workspace.operation_root,
                "retained-evidence",
                b"uncertain outcome",
            )
            .await?;
        anyhow::bail!("effect_outcome_unknown: fixture could not prove settlement")
    }
}

#[tokio::test]
async fn unknown_outcome_retains_claim_and_records_hold_without_claiming_settlement() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    assert!(f
        .run_custom_finalizer(&op, Arc::new(UnknownFinalizer), None)
        .await
        .is_err());
    let held = f.read(&op).await;
    assert_eq!(held.phase, "needs_reconciliation");
    assert!(held.worker_claimed);
    assert_eq!(held.generation, op.generation);
    assert!(held.holds_json.contains("effect_outcome_unknown"));
    assert_eq!(
        f.step_status(&op, "selected_inputs_and_target").await,
        "unknown"
    );
    assert_eq!(f.work_row(&op).await.0, "cancelled");
    assert_eq!(
        fs::read(f.op_dir(&op).join("retained-evidence")).unwrap(),
        b"uncertain outcome"
    );
    assert!(
        continuations::claim_preparation_for(&f.pool, &op.operation_id)
            .await
            .unwrap()
            .is_none()
    );
    f.assert_source_guarded(&op).await;
}

#[tokio::test]
async fn queued_hold_requires_current_unclaimed_generation_and_retains_fence() {
    let f = Fixture::new().await;
    let queued = f.reserve().await.unwrap();
    for (generation, reason) in [
        (queued.generation + 1, "effect_outcome_unknown"),
        (queued.generation, "unbounded_private_reason"),
    ] {
        assert!(continuations::hold_queued_preparation(
            &f.pool,
            &queued.operation_id,
            generation,
            reason
        )
        .await
        .is_err());
        let u = f.read(&queued).await;
        assert_eq!(u.phase, "preparing");
        assert_eq!(u.version, queued.version);
        assert_eq!(u.generation, queued.generation);
        assert!(!u.worker_claimed);
    }
    continuations::hold_queued_preparation(
        &f.pool,
        &queued.operation_id,
        queued.generation,
        "effect_outcome_unknown",
    )
    .await
    .unwrap();
    let held = f.read(&queued).await;
    assert_eq!(held.phase, "needs_reconciliation");
    assert_eq!(held.version, queued.version + 1);
    assert_eq!(held.generation, queued.generation);
    assert!(!held.worker_claimed);
    f.assert_source_guarded(&held).await;
    assert!(continuations::hold_queued_preparation(
        &f.pool,
        &held.operation_id,
        held.generation,
        "effect_outcome_unknown"
    )
    .await
    .is_err());
    assert_eq!(f.read(&held).await.version, held.version);

    let claimed = f.reserve().await.unwrap();
    let owner = continuations::claim_preparation_for(&f.pool, &claimed.operation_id)
        .await
        .unwrap()
        .unwrap();
    assert!(continuations::hold_queued_preparation(
        &f.pool,
        &owner.operation_id,
        owner.generation,
        "effect_outcome_unknown"
    )
    .await
    .is_err());
    let u = f.read(&owner).await;
    assert_eq!(u.phase, "preparing");
    assert_eq!(u.version, owner.version);
    assert!(u.worker_claimed);
    assert_eq!(f.work_row(&owner).await, ("running".into(), 1));
}

async fn assert_durably_held_unstarted(f: &Fixture, op: &Continuation) {
    let held = f.read(op).await;
    assert_eq!(held.phase, "needs_reconciliation");
    assert!(!held.worker_claimed && held.manifest_ref.is_none());
    assert!(held.holds_json.contains("effect_outcome_unknown"));
    assert!(!f.op_dir(op).exists());
    f.assert_source_guarded(op).await;
    assert_eq!(f.work_row(op).await, ("cancelled".into(), 0));
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM run_continuation_steps WHERE operation_id=?", &op.operation_id),
        0
    );
}

#[tokio::test]
async fn queued_jobs_after_unknown_owner_are_durably_held_without_effects() {
    let f = Fixture::new().await;
    let first = f.reserve().await.unwrap();
    let queued = [
        f.reserve().await.unwrap(),
        f.reserve().await.unwrap(),
        f.reserve().await.unwrap(),
    ];
    let lane = PreparationLane::new(f.pool.clone());
    let pause = Pause::at("copy:archive:code.txt");
    let job = PreparationJob::new(
        Uuid::parse_str(&first.operation_id).unwrap(),
        f.preview.clone(),
        f.root.path().to_path_buf(),
        Arc::new(UnknownFinalizer),
    )
    .with_observer(pause.clone());
    let first_ticket = lane.try_submit(job).unwrap();
    pause.reached().await;
    let tickets: Vec<_> = queued
        .iter()
        .map(|op| lane.try_submit(f.job(op)).unwrap())
        .collect();
    pause.resume();
    assert!(first_ticket.wait().await.is_err());
    for ticket in tickets {
        assert!(ticket.wait().await.is_err());
    }
    lane.shutdown().await.unwrap();
    let owner = f.read(&first).await;
    assert_eq!(owner.phase, "needs_reconciliation");
    assert!(owner.worker_claimed);
    for op in &queued {
        assert_durably_held_unstarted(&f, op).await;
    }
}

#[tokio::test]
async fn dropped_lane_durably_holds_queued_job_without_claiming_or_copying() {
    let f = Fixture::new().await;
    let (active, queued) = (f.reserve().await.unwrap(), f.reserve().await.unwrap());
    let lane = PreparationLane::new(f.pool.clone());
    let pause = Pause::at("copy:archive:code.txt");
    let active_ticket = lane
        .try_submit(f.job(&active).with_observer(pause.clone()))
        .unwrap();
    pause.reached().await;
    let queued_ticket = lane.try_submit(f.job(&queued)).unwrap();
    drop(lane);
    pause.resume();
    assert!(active_ticket.wait().await.is_err());
    assert!(queued_ticket.wait().await.is_err());
    assert_eq!(f.read(&queued).await.generation, queued.generation);
    assert_durably_held_unstarted(&f, &queued).await;
}

#[tokio::test]
async fn new_reservation_is_rejected_while_global_unknown_worker_retains_claim() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    assert!(f
        .run_custom_finalizer(&op, Arc::new(UnknownFinalizer), None)
        .await
        .is_err());
    assert!(f
        .reserve()
        .await
        .unwrap_err()
        .to_string()
        .contains("effect_outcome_unknown"));
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM run_continuations"),
        1
    );
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM run_execution_fences"),
        1
    );
}

#[tokio::test]
async fn manifest_change_during_prepared_publication_wait_is_rejected() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    let (lane, pause, ticket) = f.pause_preparation(&op, "prepared:publish").await;
    fs::write(
        f.op_dir(&op).join("complete-manifest.json"),
        b"changed after verification",
    )
    .unwrap();
    pause.resume();
    let err = ticket.wait().await.unwrap_err();
    lane.shutdown().await.unwrap();
    assert!(
        err.to_string().contains("prepared_material_changed"),
        "{err:#}"
    );
    assert!(f.read(&op).await.manifest_ref.is_none());
}

#[tokio::test]
async fn paused_copy_is_off_executor_and_capacity_is_one_active_plus_three_queued() {
    let f = Fixture::new().await;
    let lane = PreparationLane::new(f.pool.clone());
    let first = f.reserve().await.unwrap();
    let pause = Pause::at("copy:archive:code.txt");
    let mut tickets = vec![lane
        .try_submit(f.job(&first).with_observer(pause.clone()))
        .unwrap()];
    pause.reached().await;
    for _ in 0..3 {
        let op = f.reserve().await.unwrap();
        tickets.push(lane.try_submit(f.job(&op)).unwrap());
    }
    assert!(lane
        .try_submit(f.job(&first))
        .err()
        .unwrap()
        .to_string()
        .contains("continuation_capacity"));
    assert!(f
        .reserve()
        .await
        .unwrap_err()
        .to_string()
        .contains("continuation_capacity"));
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM run_execution_fences"),
        4
    );
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM run_continuations WHERE worker_claimed=1"),
        1
    );
    let (idea, run, stage, normal_root) = (
        Uuid::new_v4().to_string(),
        domain::ids::RunId::new(),
        Uuid::new_v4().to_string(),
        f.root.path().join("ordinary"),
    );
    fs::create_dir(&normal_root).unwrap();
    pg_test_support::execute!(&f.pool, "INSERT INTO ideas(id,title,body,created_at) VALUES (?,'Ordinary','Independent idea','2026-09-20T00:00:00Z')", &idea);
    pg_test_support::execute!(&f.pool, "INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES (?,?,'pending','flat','Ordinary',?,?,'2026-09-20T00:00:00Z')", run.to_string(), idea, normal_root.to_str().unwrap(), normal_root.join("meta").to_str().unwrap());
    pg_test_support::execute!(&f.pool, "INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at,provider,owner_agent) VALUES (?,?,'prepare','Prepare','pending',0,1,'2026-09-20T00:00:00Z','codex','fixture')", &stage, run.to_string());
    let (events, queue, due) = (
        engine::event_bus::new_bus(16),
        engine::work_queue::WorkQueue::new(f.pool.clone()),
        chrono::Utc::now() - chrono::Duration::seconds(5),
    );
    db::repos::work_items::enqueue(
        &f.pool,
        &db::work_item::WorkItem {
            id: "ordinary".into(),
            kind: db::work_item::WorkItemKind::AdvanceRun,
            payload_json: serde_json::json!({"run_id":run}).to_string(),
            status: db::work_item::WorkItemStatus::Pending,
            run_id: Some(run),
            stage_id: None,
            created_at: due,
            scheduled_at: due,
            attempt_count: 0,
            last_error: None,
        },
    )
    .await
    .unwrap();
    let orchestrator = Arc::new(engine::orchestrator::Orchestrator::new(
        f.pool.clone(),
        events.clone(),
        queue.clone(),
    ));
    let executor = engine::executor::BackgroundExecutor::new(
        f.pool.clone(),
        queue,
        orchestrator,
        Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])),
        events,
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(5), executor.process_next_item())
            .await
            .unwrap()
            .unwrap()
    );
    assert_eq!(
        pg_test_support::scalar!(String; &f.pool, "SELECT status FROM work_items WHERE id='ordinary'"),
        "completed"
    );
    assert_eq!(
        db::repos::runs::find_by_id(&f.pool, run)
            .await
            .unwrap()
            .unwrap()
            .status,
        domain::run::RunStatus::Running
    );
    assert_eq!(
        pg_test_support::scalar!(String; &f.pool, "SELECT status FROM stage_executions WHERE id=?", &stage),
        "running"
    );
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM work_items WHERE run_id=? AND kind='invoke_agent' AND status='pending'", run.to_string()),
        1
    );
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM provider_sessions"),
        0
    );
    assert!(!*pause.released.lock().unwrap());
    pause.resume();
    for ticket in tickets {
        assert_eq!(ticket.wait().await.unwrap().phase, "prepared");
    }
    lane.shutdown().await.unwrap();
    let prepared = f.read(&first).await;
    assert!(!prepared.worker_claimed);
    let manifest = fs::read(prepared.manifest_ref.unwrap()).unwrap();
    assert_eq!(
        ContentDigest::of(&manifest),
        ContentDigest::from_sha256_hex(&prepared.manifest_sha256.unwrap()).unwrap()
    );
    assert_eq!(
        fs::read(f.op_dir(&first).join("checkout/code.txt")).unwrap(),
        b"dirty bytes\n"
    );
    assert_eq!(
        fs::read(f.op_dir(&first).join("proposal.md")).unwrap(),
        b"Selected proposal\n"
    );
}

#[tokio::test]
async fn abort_during_copy_revokes_next_effect_and_cannot_publish() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    let (lane, pause, ticket) = f.pause_preparation(&op, "copy:archive:code.txt").await;
    f.begin_abort(&op).await;
    pause.resume();
    assert!(ticket
        .wait()
        .await
        .unwrap_err()
        .to_string()
        .contains("continuation_stale_worker"));
    lane.shutdown().await.unwrap();
    let held = f.read(&op).await;
    assert_eq!(held.phase, "aborting");
    assert!(!held.worker_claimed && held.manifest_ref.is_none());
    assert!(!f
        .op_dir(&op)
        .join("preservation/workspace/code.txt")
        .exists());
    assert!(!f.op_dir(&op).join("checkout").exists());
    assert!(
        continuations::finish_abort(&f.pool, &op.operation_id, held.version)
            .await
            .is_err()
    );
    f.assert_source_guarded(&op).await;
}

#[tokio::test]
async fn abort_between_verified_git_steps_prevents_next_git_effect_and_keeps_evidence() {
    let f = Fixture::new().await;
    let op = f.reserve().await.unwrap();
    let index = fs::read(f.preview.source().join(".git/index")).unwrap();
    let (lane, pause, ticket) = f.pause_preparation(&op, "git:read_tree").await;
    assert_eq!(f.step_status(&op, "git_worktree").await, "verified");
    let checkout = f.op_dir(&op).join("checkout");
    let idx_out = git(&checkout, &["rev-parse", "--git-path", "index"]);
    let next_index = std::path::PathBuf::from(String::from_utf8(idx_out).unwrap().trim());
    assert!(!next_index.exists());
    f.begin_abort(&op).await;
    pause.resume();
    assert!(ticket
        .wait()
        .await
        .unwrap_err()
        .to_string()
        .contains("continuation_stale_worker"));
    lane.shutdown().await.unwrap();
    let held = f.read(&op).await;
    assert_eq!(held.phase, "aborting");
    assert!(!held.worker_claimed);
    assert!(!next_index.exists() && !checkout.join("code.txt").exists());
    assert_eq!(
        fs::read(f.preview.source().join(".git/index")).unwrap(),
        index
    );
    assert_eq!(
        fs::read(f.op_dir(&op).join("preservation/workspace/code.txt")).unwrap(),
        b"dirty bytes\n"
    );
    assert_eq!(f.step_status(&op, "git_worktree").await, "verified");
    assert_eq!(f.step_status(&op, "git_index").await, "unknown");
    assert!(
        continuations::finish_abort(&f.pool, &op.operation_id, held.version)
            .await
            .is_err()
    );
    f.assert_source_guarded(&op).await;
}

#[tokio::test]
async fn intent_is_durable_before_git_and_restart_never_repeats_unknown_effects() {
    let f = Fixture::new().await;
    let (op, queued) = (f.reserve().await.unwrap(), f.reserve().await.unwrap());
    let (lane, pause, ticket) = f.pause_preparation(&op, "git:worktree_add").await;
    let queued_ticket = lane.try_submit(f.job(&queued)).unwrap();
    let q = "SELECT status,intent_json FROM run_continuation_steps WHERE operation_id=? AND step_key='git_worktree'";
    let step: (String, String) = sqlx::query_as(q)
        .bind(&op.operation_id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(step.0, "dispatching");
    assert!(step.1.contains(f.preview.head()));
    assert!(git(
        f.preview.source(),
        &[
            "branch",
            "--list",
            &format!("carry-forward-{}", op.operation_id)
        ]
    )
    .is_empty());
    continuations::recover_preparations(&f.pool).await.unwrap();
    pause.resume();
    assert!(ticket.wait().await.is_err() && queued_ticket.wait().await.is_err());
    lane.shutdown().await.unwrap();
    let held = f.read(&op).await;
    assert_eq!(held.phase, "needs_reconciliation");
    assert!(held.worker_claimed);
    assert!(f.run_job(&op).await.is_err());
    assert_eq!(f.step_status(&op, "git_worktree").await, "unknown");
    assert!(!f.op_dir(&op).join("checkout").exists() && !f.op_dir(&queued).exists());
    f.assert_source_guarded(&op).await;
}

#[tokio::test]
async fn stored_deadline_includes_queue_wait_and_claim_is_for_exact_job() {
    let f = Fixture::new().await;
    let (unsubmitted, first, queued) = (
        f.reserve().await.unwrap(),
        f.reserve().await.unwrap(),
        f.expired_reservation().await,
    );
    let lane = PreparationLane::new(f.pool.clone());
    let pause = Pause::at("copy:archive:code.txt");
    let first_ticket = lane
        .try_submit(f.job(&first).with_observer(pause.clone()))
        .unwrap();
    pause.reached().await;
    assert!(!f.read(&unsubmitted).await.worker_claimed);
    let queued_ticket = lane.try_submit(f.job(&queued)).unwrap();
    pause.resume();
    assert_eq!(first_ticket.wait().await.unwrap().phase, "prepared");
    assert!(queued_ticket.wait().await.is_err());
    lane.shutdown().await.unwrap();
    let held = f.read(&queued).await;
    assert_eq!(held.phase, "needs_reconciliation");
    assert!(held.holds_json.contains("continuation_budget_exceeded"));
    assert!(!f.op_dir(&queued).exists() && !f.op_dir(&unsubmitted).exists());
}

#[tokio::test]
async fn queued_abort_revokes_job_before_claim_and_ticket_loss_does_not_cancel_accepted_work() {
    let f = Fixture::new().await;
    let (first, queued) = (f.reserve().await.unwrap(), f.reserve().await.unwrap());
    let lane = PreparationLane::new(f.pool.clone());
    let pause = Pause::at("copy:archive:code.txt");
    let first_ticket = lane
        .try_submit(f.job(&first).with_observer(pause.clone()))
        .unwrap();
    pause.reached().await;
    let queued_ticket = lane.try_submit(f.job(&queued)).unwrap();
    let abort = continuations::begin_abort(&f.pool, &queued.operation_id, queued.version)
        .await
        .unwrap();
    continuations::finish_abort(&f.pool, &queued.operation_id, abort.version)
        .await
        .unwrap();
    drop(first_ticket);
    pause.resume();
    assert!(queued_ticket.wait().await.is_err());
    lane.shutdown().await.unwrap();
    assert_eq!(f.read(&first).await.phase, "prepared");
    assert_eq!(f.read(&queued).await.phase, "aborted");
    assert!(!f.op_dir(&queued).exists());
    assert_eq!(f.work_row(&queued).await.1, 0);
}
