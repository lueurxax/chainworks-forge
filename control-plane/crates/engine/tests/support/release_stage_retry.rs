//! An operator retries a versioned release stage. Its failed step never happened:
//! the operator said so, or recovery proved that it was never dispatched. The
//! stage runs again under a new approval, and only that step is performed again.
use super::*;
use db::repos::{approvals, workflow_outputs};
use db::work_item::WorkItemKind;
use domain::approval::ApprovalDecision;
use domain::commands::{
    ApprovalResolutionDecision, CallerContext, Command as Operator, ForceReconcileSideEffectCmd,
    ResolveApprovalCmd, RetryStageCmd,
};
use domain::side_effect::EffectKind;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;

const GATE: &str = "state_11_manual_release";
const REVIEW: &str = "state_10_implementation_refined";

fn install_script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

struct Release {
    pool: sqlx::PgPool,
    executor: BackgroundExecutor,
    run: RunId,
}

impl Release {
    async fn operator(&self, command: Operator, tool: &str, request: String) -> anyhow::Result<()> {
        self.command("operator", command, tool, request).await
    }

    async fn command(&self, principal: &str, command: Operator, tool: &str, request: String) -> anyhow::Result<()> {
        let handler = engine::command_handler::CommandHandler::new(
            self.pool.clone(),
            event_bus::new_bus(8),
            WorkQueue::new(self.pool.clone()),
        );
        let caller = CallerContext::mcp(principal, &domain::PrincipalClass::Operator, tool).with_request_id(request);
        Box::pin(handler.handle(command, caller)).await.map(|_| ())
    }

    async fn retry(&self) -> anyhow::Result<()> {
        self.retry_as("operator").await
    }

    async fn retry_as(&self, principal: &str) -> anyhow::Result<()> {
        let request = uuid::Uuid::new_v4().to_string();
        let command = Operator::RetryStage(RetryStageCmd {
            run_id: self.run,
            stage_id: GATE.into(),
            consume_quota_budget_now: false,
            agent_execution_id: None,
            legacy_discovery_override_policy: None,
            legacy_discovery_override_reason: None,
            operator_instruction: None,
            request_id: Some(request.clone()),
        });
        self.command(principal, command, "stages.retry", request).await
    }

    /// Work through the queue until `sql` returns true.
    async fn work_until(&self, what: &str, sql: &'static str) {
        let mut failures = Vec::new();
        for _ in 0..600 {
            let reached: bool = sqlx::query_scalar(sql).fetch_one(&self.pool).await.unwrap();
            if reached {
                return;
            }
            match Box::pin(self.executor.process_next_item()).await {
                Ok(true) => {}
                Ok(false) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
                Err(error) => failures.push(format!("{error:#}")),
            }
        }
        panic!("never reached: {what}; {failures:#?}");
    }

    async fn approve(&self) {
        self.work_until("a release approval request", "SELECT EXISTS(SELECT 1 FROM approvals WHERE decision='requested')").await;
        let requested = approvals::list_by_run(&self.pool, self.run).await.unwrap();
        let requested = requested.iter().find(|a| a.decision == ApprovalDecision::Requested).unwrap();
        let request = uuid::Uuid::new_v4().to_string();
        let command = Operator::ResolveApproval(ResolveApprovalCmd {
            approval_id: requested.id,
            decision: ApprovalResolutionDecision::Approved,
            rationale: None,
            run_id: self.run,
            stage_id: GATE.into(),
            idempotency_key: None,
            request_id: Some(request.clone()),
            request_version: None,
            bundle_sha256: None,
        });
        self.operator(command, "approvals.resolve", request).await.unwrap();
    }

    /// Record that the held effect never happened.
    async fn declare_not_performed(&self) {
        let effect_id = sqlx::query_scalar("SELECT id FROM side_effects WHERE status='needs_reconciliation'")
            .fetch_one(&self.pool)
            .await
            .unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let decision = serde_json::json!({
            "schema_version": "side_effect_decision_v1", "decision": "not_performed",
            "operator_notes": "Checked by hand: nothing was written."
        });
        let command = Operator::ForceReconcileSideEffect(ForceReconcileSideEffectCmd {
            effect_id, request_id: request_id.clone(), decision_json: decision.to_string(),
        });
        self.operator(command, "side_effects.force_reconcile", request_id).await.unwrap();
    }

    /// Approve the first attempt and let it fail.
    async fn fail_first_attempt(&self) {
        self.approve().await;
        self.work_until("a failed first attempt", "SELECT NOT EXISTS(SELECT 1 FROM work_items WHERE status IN ('pending','running'))").await;
    }

    /// How many effects of `kind` were dispatched.
    async fn dispatched(&self, kind: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM side_effects WHERE effect_kind=$1 AND external_write_attempted=1")
            .bind(kind)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// Every attempt to perform an external write, by kind and outcome.
    async fn attempts(&self) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT e.effect_kind,COALESCE(a.exit_status,'open') FROM side_effect_attempts a
             JOIN side_effects e ON e.id=a.side_effect_id ORDER BY a.started_at",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }
}

async fn start(root: &Path, repo: &str, target: String) -> Release {
    enable_release_side_effects();
    let pool = test_pool().await;
    let (idea, id) = (make_idea(IdeaId::new()), RunId::new());
    let mut run = make_run(id, idea.id, repo, root.to_str().unwrap());
    configure_release_plan_paths(&mut run);
    set_delivery_target(&mut run, target);
    let plan = workflow::compiler::compile(
        run.workflow_yaml_path.as_deref().unwrap(),
        run.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    assert!(plan.versioned_outputs);
    let inputs = plan.states[GATE].post_approval_tasks[0].inputs.clone();
    run.workflow_snapshot_json = Some(plan.workflow_snapshot_json);
    run.workflow_snapshot_hash = Some(plan.workflow_snapshot_hash);
    run.catalog_snapshot_json = Some(plan.catalog_snapshot_json);
    run.catalog_snapshot_hash = Some(plan.catalog_snapshot_hash);
    // The gate's inputs come from the stage before it.
    run.current_state = Some(REVIEW.into());
    ideas::insert(&pool, &idea).await.unwrap();
    runs::insert(&pool, &run).await.unwrap();

    let reviewed = make_stage(StageExecutionId::new(), id, REVIEW);
    stages::insert(&pool, &reviewed).await.unwrap();
    workflow_outputs::commit(&pool, &workflow_outputs::CommitOutputs {
        run_id: id,
        stage_execution_id: &reviewed.id.to_string(),
        agent_execution_id: None,
        expected_generation: 0,
        idempotency_key: "reviewed",
        inputs: &[],
        outputs: &inputs.into_iter().map(|name| (name, "{}".to_owned())).collect(),
    })
    .await
    .unwrap();

    stages::update_status(&pool, reviewed.id, domain::stage::StageStatus::Completed).await.unwrap();
    sqlx::query("UPDATE runs SET current_state=$1").bind(GATE).execute(&pool).await.unwrap();

    let mut gate = make_stage(StageExecutionId::new(), id, GATE);
    gate.stage_type = Some("manual_gate".into());
    gate.owner_agent = Some("lead_orchestrator".into());
    gate.status = domain::stage::StageStatus::Pending;
    stages::insert(&pool, &gate).await.unwrap();
    WorkQueue::new(pool.clone())
        .enqueue(WorkItemKind::AdvanceRun, Some(id), None, serde_json::json!({"run_id": id}))
        .await
        .unwrap();
    Release { executor: versioned_release_pairs::restart(&pool), pool, run: id }
}

/// Resolve the held effect of `kind`, then approve a second attempt of the stage.
async fn retry_after(release: &Release, kind: &str, resolve: impl Future<Output = ()>) {
    let failed: String = sqlx::query_scalar("SELECT effect_kind FROM side_effects WHERE status<>'settled'")
        .fetch_one(&release.pool)
        .await
        .unwrap();
    assert_eq!(failed, kind);

    let refused = release.retry().await.unwrap_err().to_string();
    assert!(refused.contains("requires_effect_reconciliation"), "{refused}");
    resolve.await;
    let first = release.attempts().await;

    release.retry().await.unwrap();
    release.work_until("a second approval request", "SELECT EXISTS(SELECT 1 FROM approvals WHERE decision='requested')").await;
    assert_eq!(release.attempts().await, first, "nothing may run before the new approval");
    release.approve().await;
}

/// Do the same and let the second attempt release everything.
async fn release_after(release: &Release, kind: &str, resolve: impl Future<Output = ()>) {
    retry_after(release, kind, resolve).await;
    release.work_until("an accepted upload", "SELECT EXISTS(SELECT 1 FROM side_effects WHERE effect_kind='connect_upload' AND status='settled')").await;
}

fn times(attempts: &[(String, String)], kind: &str) -> usize {
    attempts.iter().filter(|(k, _)| k == kind).count()
}

#[tokio::test]
#[ignore = "needs the versioned release fixtures and PostgreSQL gate fixes of P117"]
async fn versioned_commit_that_never_happened_is_made_once_after_a_new_approval() {
    in_stub_build(|root| Box::pin(async move {
        let (repo, remote) = init_release_repo(&root);
        let hook = Path::new(&repo).join(".git/hooks/pre-commit");
        install_script(&hook, "#!/bin/sh\nexit 1\n");
        let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&root, false);
        let release = start(&root, &repo, receiver.target.clone()).await;
        release.fail_first_attempt().await;
        release_after(&release, "git_commit", async {
            std::fs::remove_file(&hook).unwrap();
            release.declare_not_performed().await;
        })
        .await;

        let attempts = release.attempts().await;
        let counts = ["git_commit", "git_push", "build_archive", "connect_upload"].map(|kind| times(&attempts, kind));
        assert_eq!(counts, [2, 1, 1, 1], "{attempts:?}");
        assert_eq!(git_output(Path::new(&repo), &["rev-list", "--count", "HEAD"]).trim(), "2");
        let pushed = git_output(Path::new(&remote), &["rev-parse", "refs/heads/release/test"]);
        assert_eq!(pushed, git_output(Path::new(&repo), &["rev-parse", "HEAD"]));
    })).await;
}

/// Git dies right after it made the commit, and the worktree changes before the
/// operator says that nothing happened.
#[tokio::test]
#[ignore = "needs the versioned release fixtures and PostgreSQL gate fixes of P117"]
async fn versioned_commit_that_did_happen_is_not_repeated_after_a_wrong_not_performed() {
    in_stub_build(|root| Box::pin(async move {
        let (repo, remote) = init_release_repo(&root);
        let hook = Path::new(&repo).join(".git/hooks/post-commit");
        install_script(&hook, "#!/bin/sh\nkill -9 $PPID\n");
        let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&root, false);
        let release = start(&root, &repo, receiver.target.clone()).await;
        release.fail_first_attempt().await;
        retry_after(&release, "git_commit", async {
            assert_eq!(git_output(Path::new(&repo), &["rev-list", "--count", "HEAD"]).trim(), "2");
            std::fs::remove_file(&hook).unwrap();
            std::fs::write(Path::new(&repo).join("changed-afterwards"), "x").unwrap();
            release.declare_not_performed().await;
        })
        .await;
        release.work_until("a refused second attempt", "SELECT EXISTS(SELECT 1 FROM side_effects WHERE status='needs_reconciliation')
            AND NOT EXISTS(SELECT 1 FROM work_items WHERE status IN ('pending','running'))").await;

        let made = git_output(Path::new(&repo), &["rev-parse", "HEAD"]);
        let error: String = sqlx::query_scalar("SELECT last_error FROM side_effects WHERE status='needs_reconciliation'")
            .fetch_one(&release.pool)
            .await
            .unwrap();
        assert!(error.contains(made.trim()), "{error}");
        assert_eq!(git_output(Path::new(&repo), &["rev-list", "--count", "HEAD"]).trim(), "2");
        assert_eq!(git_output(Path::new(&repo), &["status", "--porcelain"]).trim(), "?? changed-afterwards");
        assert_eq!(git_output(Path::new(&remote), &["for-each-ref"]).trim(), "");
        // The first operator's identical request would only replay the retry that was accepted.
        let held = release.retry_as("another-operator").await.unwrap_err().to_string();
        assert!(held.contains("requires_effect_reconciliation"), "{held}");
    })).await;
}

#[tokio::test]
#[ignore = "needs the versioned release fixtures and PostgreSQL gate fixes of P117"]
async fn versioned_archive_that_never_happened_is_built_once_more_and_reuses_the_pushed_commit() {
    in_stub_build(|root| Box::pin(async move {
        let (repo, remote) = init_release_repo(&root);
        let broken = root.join("broken");
        std::fs::write(&broken, "").unwrap();
        let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&root, false);
        let release = start(&root, &repo, receiver.target.clone()).await;
        release.fail_first_attempt().await;
        release_after(&release, "build_archive", async {
            std::fs::remove_file(&broken).unwrap();
            release.declare_not_performed().await;
        })
        .await;

        let attempts = release.attempts().await;
        let counts = ["git_commit", "git_push", "build_archive", "connect_upload"].map(|kind| times(&attempts, kind));
        assert_eq!(counts, [1, 1, 2, 1], "{attempts:?}");
        assert_eq!(std::fs::read_to_string(root.join("builds")).unwrap().lines().count(), 2);
        assert_eq!(git_output(Path::new(&repo), &["rev-list", "--count", "HEAD"]).trim(), "2");
        let pushed = git_output(Path::new(&remote), &["rev-parse", "refs/heads/release/test"]);
        assert_eq!(pushed, git_output(Path::new(&repo), &["rev-parse", "HEAD"]));
    })).await;
}

/// The daemon stopped after it had leased the effect of `kind` and before it sent
/// anything. Recovery releases the effect, and a stage retry sends it once.
async fn send_after_recovery(release: &Release, kind: EffectKind, target: String) {
    let stages = stages::list_by_run(&release.pool, release.run).await.unwrap();
    let gate = stages.iter().find(|stage| stage.stage_id == GATE).unwrap();
    let name = kind.to_string();
    let abandoned = undispatched_release::abandon_before_dispatch(&release.pool, gate, kind, target, serde_json::json!({})).await;
    release_after(release, &name, async {
        assert_eq!(release.dispatched(&name).await, 0);
        undispatched_release::recover_after_lease(&release.pool, release.run, &abandoned).await;
    })
    .await;
    assert_eq!(release.dispatched(&name).await, 1);
}

/// What reached the receivers: pushed refs, upload requests and stored uploads.
fn received(root: &Path, remote: &str) -> (usize, String) {
    let uploads = Command::new("/usr/bin/sqlite3")
        .arg("-readonly")
        .arg(root.join("receiver.db"))
        .arg("SELECT (SELECT COUNT(*) FROM requests),(SELECT COUNT(*) FROM uploads)")
        .output()
        .unwrap();
    let pushes = std::fs::read_to_string(Path::new(remote).join("received-updates")).unwrap();
    (pushes.lines().count(), String::from_utf8_lossy(&uploads.stdout).trim().to_owned())
}

fn count_pushes(remote: &str) {
    install_script(&Path::new(remote).join("hooks/post-receive"), "#!/bin/sh\ncat >> received-updates\n");
}

#[tokio::test]
#[ignore = "needs the versioned release fixtures and PostgreSQL gate fixes of P117"]
async fn versioned_push_that_was_never_dispatched_is_sent_once_after_a_stage_retry() {
    in_stub_build(|root| Box::pin(async move {
        let (repo, remote) = init_release_repo(&root);
        count_pushes(&remote);
        // Two push destinations stop the first attempt before it records a push.
        for url in [remote.as_str(), "/nowhere"] {
            git(Path::new(&repo), &["remote", "set-url", "--add", "--push", "origin", url]);
        }
        let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&root, false);
        let release = start(&root, &repo, receiver.target.clone()).await;
        release.fail_first_attempt().await;
        git(Path::new(&repo), &["config", "--unset-all", "remote.origin.pushurl"]);
        send_after_recovery(&release, EffectKind::GitPush, "refs/heads/release/test".into()).await;

        let attempts = release.attempts().await;
        let counts = ["git_commit", "git_push", "build_archive", "connect_upload"].map(|kind| times(&attempts, kind));
        assert_eq!(counts, [1, 2, 1, 1], "{attempts:?}");
        assert_eq!(received(&root, &remote), (1, "1|1".into()));
    })).await;
}

#[tokio::test]
#[ignore = "needs the versioned release fixtures and PostgreSQL gate fixes of P117"]
async fn versioned_upload_that_was_never_dispatched_is_sent_once_after_a_stage_retry() {
    in_stub_build(|root| Box::pin(async move {
        let (repo, remote) = init_release_repo(&root);
        count_pushes(&remote);
        // An unreachable receiver stops the first attempt before it records an upload.
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let release = start(&root, &repo, format!("http://127.0.0.1:{unused}/upload")).await;
        release.fail_first_attempt().await;
        let receiver = versioned_release_pairs::p117_receiver::Receiver::start(&root, false);
        let mut run = runs::find_by_id(&release.pool, release.run).await.unwrap().unwrap();
        set_delivery_target(&mut run, receiver.target.clone());
        sqlx::query("UPDATE runs SET delivery_configuration_json=$1")
            .bind(&run.delivery_configuration_json)
            .execute(&release.pool)
            .await
            .unwrap();
        let checksum: String = sqlx::query_scalar(
            "SELECT forge.field(forge.field(observed_evidence_summary_json,'$.content'),'$.checksum_sha256')
             FROM side_effects WHERE effect_kind='build_archive' AND status='settled'",
        )
        .fetch_one(&release.pool)
        .await
        .unwrap();
        let target = format!("connect://sandbox:{}:{checksum}", receiver.target);
        send_after_recovery(&release, EffectKind::ConnectUpload, target).await;

        let attempts = release.attempts().await;
        let counts = ["git_commit", "git_push", "build_archive", "connect_upload"].map(|kind| times(&attempts, kind));
        assert_eq!(counts, [1, 1, 1, 2], "{attempts:?}");
        assert_eq!(received(&root, &remote), (1, "1|1".into()));
    })).await;
}

/// Run the test in a child process whose `xcodebuild` writes one small product,
/// counts its runs and fails while the file `broken` exists.
async fn in_stub_build<F>(test: F)
where
    F: FnOnce(std::path::PathBuf) -> std::pin::Pin<Box<dyn Future<Output = ()>>>,
{
    if let Ok(root) = std::env::var("RELEASE_RETRY_FIXTURE") {
        return test(root.into()).await;
    }
    let root = tempfile::tempdir().unwrap();
    install_script(&root.path().join("xcodebuild"), r#"#!/bin/sh
echo run >> "$RELEASE_RETRY_FIXTURE/builds"
[ -e "$RELEASE_RETRY_FIXTURE/broken" ] && exit 1
for setting in "$@"; do
  case "$setting" in CONFIGURATION_BUILD_DIR=*) echo product > "${setting#*=}/Fixture" ;; esac
done
"#);
    let name = std::thread::current().name().unwrap().to_owned();
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture", "--include-ignored"])
        .env("RELEASE_RETRY_FIXTURE", root.path())
        .env("PATH", format!("{}:{}", root.path().display(), std::env::var("PATH").unwrap()))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
