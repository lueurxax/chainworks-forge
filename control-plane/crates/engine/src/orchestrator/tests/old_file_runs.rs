//! Runs from before the database results: a frozen workflow that says `files` or names no transport.
use super::*;
use domain::commands::{ApprovalResolutionDecision, ApproveStageCmd, CallerContext, Command, ResolveApprovalCmd, RetryRunCmd, RetryStageCmd, StartRunCmd};
use workflow::compiler::FILE_TRANSPORT_REMOVED;

const FIRST_STATE: &str = "state_1_idea_received";

fn refused<T>(result: Result<T>) -> bool {
    matches!(result, Err(error) if format!("{error:#}").contains(FILE_TRANSPORT_REMOVED))
}

async fn seed_api_run(pool: &PgPool, root: &std::path::Path) -> Run {
    let plan = compile_full_mvp_live_plan();
    let mut run = test_run(RunId::new());
    run.workspace_root = root.to_string_lossy().into_owned();
    run.artifact_root = root.join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(root.join("meta").join(run.id.to_string()).to_string_lossy().into_owned());
    run.current_state = Some(plan.initial_state.clone());
    set_snapshot_quartet(&mut run, &plan.workflow_snapshot_json, &plan.catalog_snapshot_json);
    seed_idea_and_run(pool, &run).await;
    run
}

/// Give the run the frozen workflow that an old daemon stored for it.
async fn make_old(pool: &PgPool, run: &mut Run, transport: Option<&str>) {
    let mut workflow: serde_json::Value = serde_json::from_str(run.workflow_snapshot_json.as_deref().unwrap()).unwrap();
    let execution = workflow["workflow"]["execution"].as_object_mut().unwrap();
    assert_eq!(execution.remove("artifact_transport").unwrap(), "versioned_api");
    if let Some(transport) = transport { execution.insert("artifact_transport".into(), transport.into()); }
    let catalog = run.catalog_snapshot_json.clone().unwrap();
    set_snapshot_quartet(run, &workflow.to_string(), &catalog);
    sqlx::query("UPDATE runs SET workflow_snapshot_json=$1, workflow_snapshot_hash=$2 WHERE id=$3").bind(run.workflow_snapshot_json.as_deref())
        .bind(run.workflow_snapshot_hash.as_deref()).bind(run.id.to_string()).execute(pool).await.unwrap();
}

async fn pending(pool: &PgPool, run: RunId, kind: WorkItemKind) -> usize {
    work_items::list_by_run(pool, run).await.unwrap().into_iter().filter(|item| item.kind == kind && item.status == WorkItemStatus::Pending).count()
}

fn handler(pool: &PgPool) -> crate::command_handler::CommandHandler {
    crate::command_handler::CommandHandler::new(pool.clone(), crate::event_bus::new_bus(64), WorkQueue::new(pool.clone()))
}

fn executor(pool: &PgPool) -> crate::executor::BackgroundExecutor {
    crate::executor::BackgroundExecutor::new(pool.clone(), WorkQueue::new(pool.clone()), std::sync::Arc::new(test_orchestrator(pool)),
        std::sync::Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![])), crate::event_bus::new_bus(64))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_file_run_never_advances() {
    let pool = test_pool().await;
    let root = tempfile::tempdir().unwrap();
    for transport in [None, Some("files")] {
        let mut run = seed_api_run(&pool, root.path()).await;
        make_old(&pool, &mut run, transport).await;
        assert!(refused(test_orchestrator(&pool).advance_run(run.id).await), "{transport:?}");
        assert!(stages::list_by_run(&pool, run.id).await.unwrap().is_empty());
        assert!(work_items::list_by_run(&pool, run.id).await.unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn start_run_refuses_a_workflow_that_asks_for_files() {
    let pool = test_pool().await;
    let root = tempfile::tempdir().unwrap();
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let source = std::fs::read_to_string(examples.join("workflows/full-mvp-live.yaml")).unwrap();
    let old = source.replace("artifact_transport: versioned_api", "artifact_transport: files");
    assert_ne!(source, old);
    let workflow = root.path().join("workflow.yaml");
    std::fs::write(&workflow, old).unwrap();
    let idea = test_idea(IdeaId::new());
    ideas::insert(&pool, &idea).await.unwrap();
    let command = Command::StartRun(StartRunCmd { idea_id: idea.id, workflow_id: "old".into(), workflow_title: "Old".into(),
        workspace_root: root.path().to_string_lossy().into_owned(), artifact_root: root.path().join("artifacts").to_string_lossy().into_owned(),
        delivery_configuration_json: None, workflow_yaml_path: workflow.to_string_lossy().into_owned(),
        agent_catalog_yaml_path: examples.join("agents/agents.yaml").to_string_lossy().into_owned(), review_routing_json: None,
        rollout_contract_preflight_policy_json: None, closeout_readiness_mode: None });
    assert!(refused(handler(&pool).handle(command, CallerContext::test_fixture()).await));
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM runs").fetch_one(&pool).await.unwrap(), 0);
}

/// An operator must hear the refusal from the command itself, and the run must stay as it was.
#[tokio::test(flavor = "multi_thread")]
async fn commands_that_resume_a_run_refuse_an_old_file_run() {
    let pool = test_pool().await;
    let root = tempfile::tempdir().unwrap();
    let mut accepted = Vec::new();
    for transport in [None, Some("files")] {
        for name in ["retry one agent", "retry stage", "retry run", "approve stage", "resolve approval"] {
            let mut run = seed_api_run(&pool, root.path()).await;
            make_old(&pool, &mut run, transport).await;
            let approval = matches!(name, "approve stage" | "resolve approval");
            let status = if approval { RunStatus::WaitingApproval } else { RunStatus::Blocked };
            runs::update_status(&pool, run.id, status.clone()).await.unwrap();
            let stage = test_stage(run.id, FIRST_STATE, "Idea received", if approval { StageStatus::WaitingApproval } else { StageStatus::Failed });
            stages::insert(&pool, &stage).await.unwrap();
            let approval_id = ApprovalId::new();
            if approval {
                db::repos::approvals::insert(&pool, &Approval { id: approval_id, run_id: run.id, stage_id: FIRST_STATE.into(),
                    decision: ApprovalDecision::Requested, requested_at: Utc::now(), decided_at: None, comment: None, expires_at: None }).await.unwrap();
            }
            let request = || uuid::Uuid::new_v4().to_string();
            let retry = |agent_execution_id| Command::RetryStage(RetryStageCmd { run_id: run.id, stage_id: FIRST_STATE.into(), consume_quota_budget_now: false,
                agent_execution_id, operator_instruction: None,
                request_id: Some(request()) });
            let command = match name {
                "retry one agent" => retry(Some(AgentExecutionId::new())),
                "retry stage" => retry(None),
                "retry run" => Command::RetryRun(RetryRunCmd { run_id: run.id, request_id: request() }),
                "resolve approval" => Command::ResolveApproval(ResolveApprovalCmd { approval_id, decision: ApprovalResolutionDecision::Approved,
                    rationale: None, run_id: run.id, stage_id: FIRST_STATE.into(), idempotency_key: None,
                    request_id: Some(request()), request_version: None, bundle_sha256: None }),
                _ => Command::ApproveStage(ApproveStageCmd { run_id: run.id, stage_id: FIRST_STATE.into(), comment: None }),
            };
            let result = handler(&pool).handle(command, CallerContext::test_fixture()).await;
            let outcome = result.as_ref().map(|_| "accepted".to_string()).unwrap_or_else(|error| format!("{error:#}"));
            let now = runs::find_by_id(&pool, run.id).await.unwrap().unwrap().status;
            let stages = stages::list_by_run(&pool, run.id).await.unwrap().len();
            if !refused(result) || now != status || stages != 1 { accepted.push(format!("{name}, {transport:?}: {outcome}; run {now}, {stages} stages")); }
        }
    }
    assert!(accepted.is_empty(), "{accepted:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_recovery_finishes_beside_an_old_file_run_and_the_others_advance() {
    let pool = test_pool().await;
    let root = tempfile::tempdir().unwrap();
    let mut old = Vec::new();
    for transport in [None, Some("files")] {
        let mut run = seed_api_run(&pool, root.path()).await;
        make_old(&pool, &mut run, transport).await;
        old.push(run.id);
    }
    let good = seed_api_run(&pool, root.path()).await.id;
    let recovery = crate::recovery::RecoveryService::new(pool.clone(), WorkQueue::new(pool.clone()), crate::event_bus::new_bus(64));
    let summary = recovery.run_startup_repair_and_drain().await.expect("an old run must not stop the daemon from starting");
    assert_eq!(summary.runs_inspected, 3);
    for run in old.iter().chain([&good]) { assert_eq!(pending(&pool, *run, WorkItemKind::AdvanceRun).await, 1); }

    sqlx::query("UPDATE work_items SET scheduled_at='2000-01-01T00:00:00Z' WHERE kind='advance_run'").execute(&pool).await.unwrap();
    let executor = executor(&pool);
    let mut outcomes = Vec::new();
    for _ in 0..3 { outcomes.push(executor.process_next_item().await); }
    // The worker handled every item; a refusal is settled on the item itself.
    assert!(outcomes.iter().all(|outcome| matches!(outcome, Ok(true))), "{outcomes:?}");
    assert_eq!(pending(&pool, good, WorkItemKind::InvokeAgent).await, 1);
    for run in old {
        assert!(stages::list_by_run(&pool, run).await.unwrap().is_empty());
        let items = work_items::list_by_run(&pool, run).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].status, WorkItemStatus::Failed);
        assert!(items[0].last_error.as_deref().is_some_and(|error| error.contains(FILE_TRANSPORT_REMOVED)), "{:?}", items[0].last_error);
    }
}

/// The old daemon stopped while an agent of the file run was queued. The queue serves the longest waiting run first.
#[tokio::test(flavor = "multi_thread")]
async fn a_queued_agent_of_an_old_file_run_does_not_hold_the_agents_of_other_runs() {
    let pool = test_pool().await;
    let root = tempfile::tempdir().unwrap();
    let mut old = seed_api_run(&pool, root.path()).await;
    let good = seed_api_run(&pool, root.path()).await;
    for (run, due) in [(&old, "2000-01-01T00:00:00Z"), (&good, "2000-01-02T00:00:00Z")] {
        test_orchestrator(&pool).advance_run(run.id).await.unwrap();
        assert_eq!(pending(&pool, run.id, WorkItemKind::InvokeAgent).await, 1);
        sqlx::query("UPDATE work_items SET scheduled_at=$1 WHERE run_id=$2 AND kind='invoke_agent'").bind(due).bind(run.id.to_string())
            .execute(&pool).await.unwrap();
    }
    make_old(&pool, &mut old, Some("files")).await;
    let mut seen = Vec::new();
    for _ in 0..3 {
        match crate::executor::claim_next_invoke_agent_with_start(&pool).await {
            Ok(Some(claimed)) => { seen.push(format!("claimed {}", claimed.run_id)); if claimed.run_id == good.id { return; } }
            Ok(None) => seen.push("nothing".into()),
            Err(error) => seen.push(format!("{error:#}")),
        }
    }
    panic!("the agent of run {} never started: {seen:#?}", good.id);
}

/// A flat run has no frozen workflow, so no record can hold an output of its agents.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_without_a_workflow_cannot_declare_outputs() {
    let pool = test_pool().await;
    let root = tempfile::tempdir().unwrap();
    let mut run = test_run(RunId::new());
    run.workspace_root = root.path().to_string_lossy().into_owned();
    run.artifact_root = root.path().join("artifacts").to_string_lossy().into_owned();
    seed_idea_and_run(&pool, &run).await;
    let stage = test_stage(run.id, "review", "Review", StageStatus::Running);
    stages::insert(&pool, &stage).await.unwrap();
    let output = root.path().join("review.json");
    let outputs = vec![crate::contracts::DeclaredOutput { output_name: "review".into(), target_path: output.to_string_lossy().into_owned(), schema: None,
        reuse_policy: None, companion_output_name: None, companion_path: None }];
    let payload = serde_json::json!({ "run_id": run.id.to_string(), "stage_id": "review", "stage_execution_id": stage.id.to_string(), "agent_id": "reviewer",
        "task_name": "review", "provider": "codex", "prompt": "Review the change.", "session_reuse_scope": null, "declared_outputs": outputs });
    work_items::enqueue(&pool, &make_work_item("flat-outputs".into(), WorkItemKind::InvokeAgent, WorkItemStatus::Pending, run.id, "review",
        payload.to_string(), Utc::now() - Duration::seconds(3), 0)).await.unwrap();
    let error = executor(&pool).process_next_item().await.expect_err("a flat run has nowhere to hand its outputs over");
    assert!(format!("{error:#}").contains(FILE_TRANSPORT_REMOVED), "{error:#}");
    assert!(!output.exists());
    let item = work_items::find_by_id(&pool, "flat-outputs").await.unwrap().unwrap();
    assert_eq!(item.status, WorkItemStatus::Failed);
}
