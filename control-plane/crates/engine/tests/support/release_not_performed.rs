//! An operator says that a commit or an archive never happened. The stage then
//! runs again under a new approval, and only that step is performed again.
use super::*;
use db::repos::{approvals, workflow_outputs};
use db::work_item::WorkItemKind;
use domain::approval::ApprovalDecision;
use domain::commands::{
    ApprovalResolutionDecision, CallerContext, Command as Operator, ForceReconcileSideEffectCmd,
    ResolveApprovalCmd, RetryStageCmd,
};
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
        let handler = engine::command_handler::CommandHandler::new(
            self.pool.clone(),
            event_bus::new_bus(8),
            WorkQueue::new(self.pool.clone()),
        );
        let caller = CallerContext::mcp("operator", &domain::PrincipalClass::Operator, tool).with_request_id(request);
        Box::pin(handler.handle(command, caller)).await.map(|_| ())
    }

    async fn retry(&self) -> anyhow::Result<()> {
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
        self.operator(command, "stages.retry", request).await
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
        });
        self.operator(command, "approvals.resolve", request).await.unwrap();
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

/// Fail `kind`, record that it never happened, then release under a new approval.
async fn release_after_not_performed(release: &Release, kind: &str, repair: impl FnOnce()) {
    release.approve().await;
    release.work_until("a failed first attempt", "SELECT EXISTS(SELECT 1 FROM side_effects WHERE status='needs_reconciliation')
        AND NOT EXISTS(SELECT 1 FROM work_items WHERE status IN ('pending','running'))").await;
    let (effect, failed): (String, String) =
        sqlx::query_as("SELECT id,effect_kind FROM side_effects WHERE status='needs_reconciliation'")
            .fetch_one(&release.pool).await.unwrap();
    assert_eq!(failed, kind);
    let first = release.attempts().await;
    repair();

    let refused = release.retry().await.unwrap_err().to_string();
    assert!(refused.contains("requires_effect_reconciliation"), "{refused}");
    let request = uuid::Uuid::new_v4().to_string();
    let decision = serde_json::json!({
        "schema_version": "side_effect_decision_v1", "decision": "not_performed",
        "operator_notes": "Checked by hand: nothing was written."
    });
    let command = Operator::ForceReconcileSideEffect(ForceReconcileSideEffectCmd {
        effect_id: effect, request_id: request.clone(), decision_json: decision.to_string(),
    });
    release.operator(command, "side_effects.force_reconcile", request).await.unwrap();

    release.retry().await.unwrap();
    release.work_until("a second approval request", "SELECT EXISTS(SELECT 1 FROM approvals WHERE decision='requested')").await;
    assert_eq!(release.attempts().await, first, "nothing may run before the new approval");
    release.approve().await;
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
        release_after_not_performed(&release, "git_commit", || std::fs::remove_file(&hook).unwrap()).await;

        let attempts = release.attempts().await;
        let counts = ["git_commit", "git_push", "build_archive", "connect_upload"].map(|kind| times(&attempts, kind));
        assert_eq!(counts, [2, 1, 1, 1], "{attempts:?}");
        assert_eq!(git_output(Path::new(&repo), &["rev-list", "--count", "HEAD"]).trim(), "2");
        let pushed = git_output(Path::new(&remote), &["rev-parse", "refs/heads/release/test"]);
        assert_eq!(pushed, git_output(Path::new(&repo), &["rev-parse", "HEAD"]));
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
        release_after_not_performed(&release, "build_archive", || std::fs::remove_file(&broken).unwrap()).await;

        let attempts = release.attempts().await;
        let counts = ["git_commit", "git_push", "build_archive", "connect_upload"].map(|kind| times(&attempts, kind));
        assert_eq!(counts, [1, 1, 2, 1], "{attempts:?}");
        assert_eq!(std::fs::read_to_string(root.join("builds")).unwrap().lines().count(), 2);
        assert_eq!(git_output(Path::new(&repo), &["rev-list", "--count", "HEAD"]).trim(), "2");
        let pushed = git_output(Path::new(&remote), &["rev-parse", "refs/heads/release/test"]);
        assert_eq!(pushed, git_output(Path::new(&repo), &["rev-parse", "HEAD"]));
    })).await;
}

/// Run the test in a child process whose `xcodebuild` writes one small product,
/// counts its runs and fails while the file `broken` exists.
async fn in_stub_build<F>(test: F)
where
    F: FnOnce(std::path::PathBuf) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>,
{
    if let Ok(root) = std::env::var("NOT_PERFORMED_FIXTURE") {
        return test(root.into()).await;
    }
    let root = tempfile::tempdir().unwrap();
    install_script(&root.path().join("xcodebuild"), r#"#!/bin/sh
echo run >> "$NOT_PERFORMED_FIXTURE/builds"
[ -e "$NOT_PERFORMED_FIXTURE/broken" ] && exit 1
for setting in "$@"; do
  case "$setting" in CONFIGURATION_BUILD_DIR=*) echo product > "${setting#*=}/Fixture" ;; esac
done
"#);
    let name = std::thread::current().name().unwrap().to_owned();
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture", "--include-ignored"])
        .env("NOT_PERFORMED_FIXTURE", root.path())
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
