//! Provider-free ordinary approval integration against a real DB and Git checkout.

#[path = "p039_fixture/repository.rs"]
#[allow(dead_code)]
mod repository;
#[path = "p039_fixture/successor.rs"]
mod successor;

use chrono::Utc;
use db::repos::{
    approvals, run_continuation_approvals as bindings, run_continuations as continuations, runs,
    stages,
};
use domain::{
    approval::ApprovalDecision,
    commands::{ApprovalResolutionDecision, CallerContext, Command, ResolveApprovalCmd},
    ids::{RunId, StageExecutionId},
    run::Run,
    run_carry_forward::ContentDigest,
};
use engine::run_carry_forward::{
    preview::{self as preview_types, preview, InputReference, PreviewOutcome},
    read_verified_manifest,
};
use engine::{command_handler::CommandHandler, orchestrator::Orchestrator, work_queue::WorkQueue};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

const REVIEW: &str = "state_4_proposal_reviewed";
const GATE: &str = "state_6_implementation_approval";
const PREPARE: &str = "state_7_implementation_started";

struct Fixture {
    _temp: tempfile::TempDir,
    pool: sqlx::PgPool,
    run: Run,
    orchestrator: Orchestrator,
    handler: CommandHandler,
}

struct PromptFixtureAdapter {
    provider: String,
    script: PathBuf,
    marker: PathBuf,
    fail_session_new: bool,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for PromptFixtureAdapter {
    fn provider_name(&self) -> &str {
        &self.provider
    }

    fn prepare_launch_spec(
        &self,
        req: &acp::ExecutionRequest,
        _: &mut acp::adapters::LaunchResourceGuard,
    ) -> anyhow::Result<acp::adapters::AcpLaunchSpec> {
        anyhow::ensure!(
            !req.expected_outputs
                .iter()
                .any(|output| output.output_name == "approved_proposal")
                && !req
                    .expected_output_paths
                    .iter()
                    .any(|path| { Path::new(path).ends_with("proposals/approved/proposal.md") }),
            "P039 engine snapshot must not be requested as a provider-written output"
        );
        Ok(acp::adapters::AcpLaunchSpec::new("/usr/bin/python3")
            .with_arg(self.script.to_string_lossy())
            .with_arg(self.marker.to_string_lossy())
            .with_arg(serde_json::to_string(&req.expected_output_paths)?)
            .with_arg(if self.fail_session_new { "fail" } else { "ok" }))
    }

    fn prepare_session_new_spec(
        &self,
        _: &acp::ExecutionRequest,
    ) -> anyhow::Result<acp::adapters::AcpSessionNewSpec> {
        Ok(acp::adapters::AcpSessionNewSpec::new("fixture", "default"))
    }
}

impl Fixture {
    async fn execute_queued_preparation(&mut self) -> PathBuf {
        Box::pin(self.execute_preparation(false)).await
    }

    async fn execute_preparation(&mut self, fail_session_new: bool) -> PathBuf {
        // Prior transitions were driven through advance_run. Drain only their
        // redundant wakeups so process_next_item claims the ordinary InvokeAgent.
        pg_test_support::execute!(
            &self.pool,
            "UPDATE work_items SET status='completed',completed_at=$2 WHERE status IN ('running','pending') AND run_id=$1 AND kind='advance_run'",
            self.run.id.to_string(),
            Utc::now().to_rfc3339(),
        );
        let provider: String = sqlx::query_scalar("SELECT forge.field(payload_json,'$.provider') FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND status='pending' ORDER BY created_at LIMIT 1")
            .bind(self.run.id.to_string()).fetch_one(&self.pool).await.unwrap();
        let provider = domain::provider::ProviderFamily::canonicalize_known_alias(&provider)
            .unwrap_or(provider);
        let script = self._temp.path().join("prompt_fixture.py");
        let marker = self._temp.path().join("prompt_received");
        fs::write(&script, r#"import json, pathlib, sys
marker = pathlib.Path(sys.argv[1])
outputs = json.loads(sys.argv[2])
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get('method')
    result = {}
    if method == 'initialize':
        result = {'protocolVersion': 1}
    elif method == 'session/new':
        if sys.argv[3] == 'fail':
            print(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'error': {'code': -32603, 'message': 'fixture interrupted before prompt'}}), flush=True)
            break
        result = {'sessionId': 'p039-ordinary-fixture'}
    elif method == 'session/prompt':
        marker.write_text('actual session/prompt received')
        for output in outputs:
            path = pathlib.Path(output)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('tasks: []\n' if path.suffix == '.yaml' else 'Implement the freshly approved proposal\n')
        result = {'stopReason': 'end_turn', 'sessionId': 'p039-ordinary-fixture'}
    if 'id' in msg:
        print(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': result}), flush=True)
"#).unwrap();
        let acp = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
            PromptFixtureAdapter {
                provider,
                script,
                marker: marker.clone(),
                fail_session_new,
            },
        )]));
        let events = engine::event_bus::new_bus(64);
        self.restart().await;
        let queue = WorkQueue::new(self.pool.clone());
        let orchestrator = Arc::new(Orchestrator::new_with_db_writer(
            self.pool.clone(),
            events.clone(),
            WorkQueue::new(self.pool.clone()),
            db::writer::shared_writer_for(&self.pool).await.unwrap(),
        ));
        let executor = engine::executor::BackgroundExecutor::new(
            self.pool.clone(),
            queue,
            orchestrator,
            acp.clone(),
            events,
        );
        // The production due-query deliberately rounds back one second.
        // Poll the ordinary worker rather than rewriting scheduling state.
        let due_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let processed = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            loop {
                match Box::pin(executor.process_next_item()).await {
                    Ok(false) => {
                        assert!(
                            tokio::time::Instant::now() < due_deadline,
                            "ordinary InvokeAgent must become due within five seconds"
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    result => break result,
                }
            }
        })
        .await;
        acp.close_all_sessions().await;
        let processed = processed
            .expect("ordinary InvokeAgent must finish the local protocol within sixty seconds");
        match processed {
            Ok(processed) => assert!(processed),
            Err(error) => {
                let detail = format!("{error:#}");
                assert!(
                    detail.contains("stale_approval_binding")
                        || detail.contains("artifact_provenance_invalid")
                        || (fail_session_new
                            && detail.contains("fixture interrupted before prompt")),
                    "unexpected executor failure: {detail}"
                );
            }
        }
        marker
    }

    async fn restart(&mut self) {
        let path = fs::canonicalize(self._temp.path()).unwrap().join("fixture.db");
        // A PostgreSQL owner has a single lease. Close it before recovery and
        // rebuild every client against the reopened pool and its shared writer.
        self.pool.close().await;
        let (pool, writer) = repository::open_pool(&path).await;
        let events = engine::event_bus::new_bus(32);
        self.orchestrator = Orchestrator::new_with_db_writer(
            pool.clone(),
            events.clone(),
            WorkQueue::new(pool.clone()),
            writer,
        );
        self.handler = CommandHandler::new(pool.clone(), events, WorkQueue::new(pool.clone()));
        self.pool = pool;
    }

    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let (root, owned) = (base.join("repo"), base.join("operations"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir(&owned).unwrap();
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        repository::copy_tree(&repo.join("examples/agents"), &root.join("examples/agents"));
        fs::create_dir_all(root.join("examples/workflows")).unwrap();
        // This fixture replays an approval based on file artifacts written
        // before cutover. Its transport cannot follow new-run defaults.
        let mut historical: serde_yaml::Value = serde_yaml::from_slice(
            &fs::read(repo.join("examples/workflows/workflow.yaml")).unwrap(),
        )
        .unwrap();
        historical["workflow"]["execution"]["artifact_transport"] = "files".into();
        fs::write(
            root.join("examples/workflows/current.yaml"),
            serde_yaml::to_string(&historical).unwrap(),
        )
        .unwrap();
        fs::write(root.join(".gitignore"), ".chainworks/\n").unwrap();
        fs::write(root.join("product.txt"), "base\n").unwrap();
        let contract_path = "docs/evidence/rollout-contract/p039-rollout-contract.json";
        let contract: Value =
            serde_json::from_slice(&fs::read(repo.join(contract_path)).unwrap()).unwrap();
        let mut evidence_paths = vec![
            contract_path.to_owned(),
            contract["readback_fixture"].as_str().unwrap().to_owned(),
        ];
        evidence_paths.extend(
            contract["negative_fixtures"]
                .as_object()
                .unwrap()
                .values()
                .map(|p| p.as_str().unwrap().to_owned()),
        );
        for path in evidence_paths {
            fs::create_dir_all(root.join(&path).parent().unwrap()).unwrap();
            fs::copy(repo.join(&path), root.join(path)).unwrap();
        }
        repository::commit_fixture_base(&root, "fixture base");
        let (pool, _) = repository::open_pool(&base.join("fixture.db")).await;
        let (source, idea) = (RunId::new(), Uuid::new_v4().to_string());
        let metadata = root.join(format!(".chainworks/runs/{source}"));
        let seed_path = metadata.join("proposals/current/proposal.md");
        let seed = serde_json::to_vec(&json!({"title":"Continue bounded implementation work", "rollout_contract_v1":contract})).unwrap();
        repository::write_mk(&seed_path, &seed);
        let cat = root.join("examples/agents/agents.yaml");
        let plan = workflow::compiler::compile_for_new_run_v1(
            root.join("examples/workflows/current.yaml")
                .to_str()
                .unwrap(),
            cat.to_str().unwrap(),
        )
        .unwrap()
        .into_plan();
        let deliv = repository::delivery_json("fixture", &root, &owned);
        let head = repository::git_head(&root);
        repository::seed_blocked_run(
            &pool,
            &idea,
            source,
            &root,
            &root,
            &metadata,
            metadata.to_str().unwrap(),
            &plan,
            &cat,
            &deliv,
            &head,
        )
        .await;
        let seed_id = Uuid::new_v4();
        repository::insert_artifact(
            &pool,
            seed_id,
            source,
            "historical",
            "fixture",
            "proposal_current",
            "proposal_current",
            &seed_path,
            &seed,
        )
        .await;
        let preview = preview(
            &pool,
            repository::preview_input(
                source,
                deliv,
                InputReference::Artifact { id: seed_id },
                None,
            ),
        )
        .await
        .unwrap();
        let prepared = match preview {
            PreviewOutcome::Page { prepared, .. } => prepared,
            other => panic!("{other:?}"),
        };
        let op =
            successor::prepare(&pool, source, prepared, owned, "approval-test", "fixture").await;
        assert_eq!(op.phase, "prepared", "{op:?}");
        let manifest = read_verified_manifest(&op).await.unwrap();
        let run = successor::activate(&pool, &op, &manifest).await;
        let events = engine::event_bus::new_bus(128);
        Self {
            _temp: temp,
            orchestrator: Orchestrator::new(
                pool.clone(),
                events.clone(),
                WorkQueue::new(pool.clone()),
            ),
            handler: CommandHandler::new(pool.clone(), events, WorkQueue::new(pool.clone())),
            pool,
            run,
        }
    }

    async fn enter_gate(&self) -> domain::approval::Approval {
        self.finish_review().await;
        self.orchestrator.advance_run(self.run.id).await.unwrap();
        approvals::list_by_run(&self.pool, self.run.id)
            .await
            .unwrap()
            .into_iter()
            .find(|a| a.stage_id == GATE && a.decision == ApprovalDecision::Requested)
            .unwrap()
    }

    async fn finish_review(&self) {
        assert_eq!(
            runs::find_by_id(&self.pool, self.run.id)
                .await
                .unwrap()
                .unwrap()
                .current_state
                .as_deref(),
            Some(REVIEW)
        );
        // The real review dispatch has moved this activated run out of
        // Pending before a provider can finish. Let the production evaluator
        // choose and persist the transition from the completed review.
        runs::update_status(&self.pool, self.run.id, domain::run::RunStatus::Running)
            .await
            .unwrap();
        let stage = StageExecutionId::new();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at,completed_at) VALUES ($1,$2,$3,'Fresh review','completed',0,1,$4,$5)")
            .bind(stage.to_string()).bind(self.run.id.to_string()).bind(REVIEW).bind(Utc::now().to_rfc3339()).bind(Utc::now().to_rfc3339()).execute(&self.pool).await.unwrap();
        let path = Path::new(&self.run.artifact_root).join("reviews/proposal/summary.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes = serde_json::to_vec(&json!({"average_score":10,"aggregate_score":10,"min_individual_score":10,"blocker_count":0,"blocking_issues":[],"required_changes":[],"blocking_required_changes":[],"advisory_follow_ups":[],"recurring_themes":[],"summary":"Fresh review passed", "decision":"pass","pass":true})).unwrap();
        self.output(stage, REVIEW, "proposal_review_summary", &path, &bytes)
            .await;
        self.orchestrator.advance_run(self.run.id).await.unwrap();
        assert_eq!(
            runs::find_by_id(&self.pool, self.run.id)
                .await
                .unwrap()
                .unwrap()
                .current_state
                .as_deref(),
            Some(GATE)
        );
    }

    async fn output(
        &self,
        stage: StageExecutionId,
        logical_stage: &str,
        name: &str,
        path: &Path,
        bytes: &[u8],
    ) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        let agent = Uuid::new_v4();
        let now = Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,status,provider,started_at,completed_at) VALUES ($1,$2,$2,'lead_orchestrator','completed','fixture',$3,$4)")
            .bind(agent.to_string()).bind(stage.to_string()).bind(&now).bind(&now).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO agent_execution_runtime_facts(agent_execution_id,output_settlement,valid_required_outputs,created_at,updated_at) VALUES ($1,'valid_outputs_from_completed_execution',1,$2,$3)")
            .bind(agent.to_string()).bind(&now).bind(&now).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,agent_execution_id,created_at) VALUES ($1,$2,$3,'lead_orchestrator',$4,$5,'json',$6,$7,$8,'fixture',$9,$10)")
            .bind(Uuid::new_v4().to_string()).bind(self.run.id.to_string()).bind(logical_stage).bind(name).bind(name)
            .bind(path.to_str().unwrap()).bind(ContentDigest::of(bytes).as_str().trim_start_matches("sha256:")).bind(bytes.len() as i64).bind(agent.to_string()).bind(now).execute(&self.pool).await.unwrap();
    }

    async fn resolve(
        &self,
        approval: &domain::approval::Approval,
    ) -> anyhow::Result<engine::command_handler::Commanded> {
        self.decide(approval, ApprovalResolutionDecision::Approved)
            .await
    }

    async fn decide(
        &self,
        approval: &domain::approval::Approval,
        decision: ApprovalResolutionDecision,
    ) -> anyhow::Result<engine::command_handler::Commanded> {
        self.handler
            .handle(
                Command::ResolveApproval(ResolveApprovalCmd {
                    run_id: self.run.id,
                    stage_id: GATE.into(),
                    approval_id: approval.id,
                    decision,
                    rationale: Some("Fresh review accepted".into()),
                    idempotency_key: None,
                    request_id: Some(Uuid::new_v4().to_string()),
                }),
                CallerContext::mcp(
                    "operator",
                    &domain::PrincipalClass::Operator,
                    "approvals.resolve",
                ),
            )
            .await
    }

    fn write_product(&self, content: &str) {
        fs::write(
            Path::new(self.run.worktree_root.as_deref().unwrap()).join("product.txt"),
            content,
        )
        .unwrap();
    }

    async fn binding(&self) -> bindings::BindingRecord {
        bindings::current(&self.pool, self.run.id, GATE)
            .await
            .unwrap()
            .unwrap()
    }

    async fn current_state(&self) -> Option<String> {
        runs::find_by_id(&self.pool, self.run.id)
            .await
            .unwrap()
            .unwrap()
            .current_state
    }

    async fn decision(&self, id: domain::ids::ApprovalId) -> ApprovalDecision {
        approvals::find_by_id(&self.pool, id)
            .await
            .unwrap()
            .unwrap()
            .decision
    }

    async fn planner_snapshot(&self) -> Value {
        serde_json::to_value(
            engine::run_carry_forward::WorkspacePlanner::preview(
                Path::new(self.run.worktree_root.as_deref().unwrap()),
                Default::default(),
            )
            .await
            .unwrap(),
        )
        .unwrap()
    }

    async fn grant_and_prepare(&self) -> domain::approval::Approval {
        let approval = self.enter_gate().await;
        self.resolve(&approval).await.unwrap();
        Box::pin(self.orchestrator.advance_run(self.run.id))
            .await
            .unwrap();
        Box::pin(self.orchestrator.advance_run(self.run.id))
            .await
            .unwrap();
        approval
    }
}

#[tokio::test]
async fn ordinary_gate_creates_exact_binding_and_stale_code_cannot_commit_decision() {
    let f = Fixture::new().await;
    let approval = f.enter_gate().await;
    let binding = f.binding().await;
    assert_eq!(binding.approval_id, approval.id.to_string());
    let attempt: String = sqlx::query_scalar(
        "SELECT stage_execution_id FROM workflow_gate_approval_attempts WHERE approval_id=$1",
    )
    .bind(approval.id.to_string())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(attempt, binding.stage_execution_id);
    let stage = stages::find_by_id(&f.pool, binding.stage_execution_id.parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stage.status, domain::stage::StageStatus::WaitingApproval);
    f.write_product("changed after review");
    assert!(f.resolve(&approval).await.is_err());
    assert_eq!(f.decision(approval.id).await, ApprovalDecision::Requested);
}

#[tokio::test]
async fn ordinary_waiting_gate_repairs_atomic_creation_gap_after_restart() {
    let mut f = Fixture::new().await;
    f.finish_review().await;
    let fault = repository::pg_fixture::WriteProbe::install(
        &f.pool,
        "publication_guards",
        "INSERT",
        "NEW.relation='run_continuation_approval_bindings'",
        "RAISE EXCEPTION 'crash before binding publication'",
    ).await.unwrap();
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    assert!(approvals::list_by_run(&f.pool, f.run.id)
        .await
        .unwrap()
        .is_empty());
    assert!(bindings::current(&f.pool, f.run.id, GATE)
        .await
        .unwrap()
        .is_none());
    let waiting = stages::list_by_run(&f.pool, f.run.id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.stage_id == GATE)
        .unwrap();
    assert_eq!(waiting.status, domain::stage::StageStatus::WaitingApproval);
    fault.remove().await.unwrap();
    f.restart().await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    let approvals = approvals::list_by_run(&f.pool, f.run.id).await.unwrap();
    assert_eq!(
        (approvals.len(), &approvals[0].decision),
        (1, &ApprovalDecision::Requested)
    );
    let binding = f.binding().await;
    assert_eq!(
        (binding.stage_execution_id, binding.approval_id),
        (waiting.id.to_string(), approvals[0].id.to_string())
    );
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(
        approvals::list_by_run(&f.pool, f.run.id)
            .await
            .unwrap()
            .len(),
        1
    );
    f.resolve(&approvals[0]).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert!(f.binding().await.consumed_transition_id.is_some());
    assert!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent'", f.run.id.to_string())
            > 0
    );
}

#[tokio::test]
async fn ordinary_waiting_gate_holds_inconsistent_existing_binding() {
    let f = Fixture::new().await;
    let approval = f.enter_gate().await;
    let before = f.binding().await;
    f.write_product("unreviewed change");
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    let after = f.binding().await;
    assert_eq!(
        (after.approval_id, after.generation),
        (before.approval_id, before.generation)
    );
    assert_eq!(f.decision(approval.id).await, ApprovalDecision::Requested);
}

#[tokio::test]
async fn ordinary_grant_transitions_and_first_dispatch_consumes_entry_once() {
    let mut f = Fixture::new().await;
    let approval = f.enter_gate().await;
    f.resolve(&approval).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(f.current_state().await.as_deref(), Some(PREPARE));
    let binding = f.binding().await;
    assert!(binding.consumed_transition_id.is_none());
    let snapshot_path = Path::new(&f.run.artifact_root).join("proposals/approved/proposal.md");
    let before = f.planner_snapshot().await;
    fs::create_dir_all(snapshot_path.parent().unwrap()).unwrap();
    fs::write(&snapshot_path, b"unregistered approved proposal").unwrap();
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM artifacts WHERE run_id=$1 AND name='approved_proposal'", f.run.id.to_string()),
        0
    );
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent'", f.run.id.to_string()),
        0
    );
    fs::remove_file(&snapshot_path).unwrap();
    assert_eq!(before, f.planner_snapshot().await);
    let retry = Box::pin(f.orchestrator.advance_run(f.run.id)).await;
    assert_eq!(before, f.planner_snapshot().await);
    retry.unwrap();
    assert!(f.binding().await.consumed_transition_id.is_some());
    assert!(
        engine::run_carry_forward::approval::consumed_entry_evidence(&f.pool, f.run.id)
            .await
            .unwrap()
            .is_some()
    );
    let queued: i64 = pg_test_support::scalar!(
        &f.pool,
        "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND stage_id=$2",
        f.run.id.to_string(),
        PREPARE
    );
    assert!(queued > 0);
    for (stage, task) in [
        (PREPARE, "another_task"),
        (REVIEW, "freeze_approved_proposal_and_prepare_worktree"),
    ] {
        assert!(
            !engine::run_carry_forward::approval::owns_preparation_snapshot(
                &f.pool, f.run.id, stage, task
            )
            .await
            .unwrap()
        );
    }
    let approved_bytes = fs::read(&snapshot_path).unwrap();
    let marker = Box::pin(f.execute_queued_preparation()).await;
    assert!(marker.exists());
    let started = f.binding().await;
    assert!(started.first_execution_id.is_some() && started.first_execution_started_at.is_some());
    assert_eq!(fs::read(&snapshot_path).unwrap(), approved_bytes);
    f.write_product("legitimate implementation edit");
    f.restart().await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND forge.field(payload_json,'$.agent_id')='code_writer'", f.run.id.to_string()),
        1
    );
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM artifacts WHERE run_id=$1 AND name='approved_proposal' AND provider='engine'", f.run.id.to_string()),
        1
    );
    assert_eq!(
        f.binding().await.consumed_transition_id,
        f.binding().await.consumed_transition_id
    );
}

#[tokio::test]
async fn queued_but_unclaimed_preparation_rechecks_code_and_snapshot_identity_bytes() {
    for change in ["code", "snapshot_bytes", "snapshot_identity"] {
        let mut f = Fixture::new().await;
        f.grant_and_prepare().await;
        if change == "snapshot_identity" {
            let snapshot = f.binding().await.snapshot_artifact_id.unwrap();
            pg_test_support::execute!(
                &f.pool,
                "UPDATE artifacts SET is_pinned=0 WHERE id=$1",
                &snapshot
            );
            pg_test_support::execute!(&f.pool, "INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,is_pinned,created_at) SELECT $1,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,1,created_at FROM artifacts WHERE id=$2", Uuid::new_v4().to_string(), snapshot);
        } else if change == "snapshot_bytes" {
            fs::write(
                Path::new(&f.run.artifact_root).join("proposals/approved/proposal.md"),
                "changed after enqueue, before claim",
            )
            .unwrap();
        } else {
            f.write_product("changed after enqueue, before claim");
        }
        assert!(!Box::pin(f.execute_queued_preparation()).await.exists());
        assert!(f.binding().await.first_execution_started_at.is_none());
    }
}

#[tokio::test]
async fn admitted_execution_without_prompt_sent_keeps_original_tuple_after_restart() {
    let mut f = Fixture::new().await;
    f.grant_and_prepare().await;
    assert!(!Box::pin(f.execute_preparation(true)).await.exists());
    let binding = f.binding().await;
    assert!(binding.first_execution_id.is_some() && binding.first_execution_started_at.is_none());
    f.write_product("changed after failed first admission");
    f.restart().await;
    let _ = Box::pin(f.orchestrator.advance_run(f.run.id)).await;
    assert!(
        engine::run_carry_forward::approval::consumed_entry_evidence(&f.pool, f.run.id)
            .await
            .is_err()
    );
    assert!(f.binding().await.first_execution_started_at.is_none());
}

#[tokio::test]
async fn prompt_sink_failure_does_not_turn_admission_into_started_authority() {
    let mut f = Fixture::new().await;
    f.grant_and_prepare().await;
    let fault = repository::pg_fixture::WriteProbe::install(
        &f.pool,
        "publication_guards",
        "UPDATE",
        "NEW.relation='run_continuation_approval_bindings' AND NEW.facts->>'first_execution_started_at' IS DISTINCT FROM OLD.facts->>'first_execution_started_at'",
        "RAISE EXCEPTION 'started evidence unavailable'",
    ).await.unwrap();
    assert!(Box::pin(f.execute_queued_preparation()).await.exists());
    let binding = f.binding().await;
    assert!(binding.first_execution_id.is_some() && binding.first_execution_started_at.is_none());
    fault.remove().await.unwrap();
    f.write_product("changed without durable PromptSent");
    f.restart().await;
    assert!(Box::pin(f.orchestrator.advance_run(f.run.id)).await.is_err());
    assert!(f.binding().await.first_execution_started_at.is_none());
}

#[tokio::test]
async fn failed_snapshot_publication_then_restart_does_not_spend_code_freshness() {
    let mut f = Fixture::new().await;
    let approval = f.enter_gate().await;
    f.resolve(&approval).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    let snapshot = Path::new(&f.run.artifact_root).join("proposals/approved/proposal.md");
    fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
    fs::write(&snapshot, b"unregistered snapshot blocks publication").unwrap();
    assert!(Box::pin(f.orchestrator.advance_run(f.run.id))
        .await
        .is_err());
    fs::remove_file(snapshot).unwrap();
    f.write_product("unreviewed after failed publication");
    f.restart().await;
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent'", f.run.id.to_string()),
        0
    );
}

#[tokio::test]
async fn changed_code_after_grant_cannot_authorize_transition() {
    let f = Fixture::new().await;
    let approval = f.enter_gate().await;
    f.resolve(&approval).await.unwrap();
    f.write_product("changed before transition");
    let _ = f.orchestrator.advance_run(f.run.id).await;
    assert_eq!(f.current_state().await.as_deref(), Some(GATE));
    assert!(f.binding().await.consumed_transition_id.is_none());
    assert_eq!(f.decision(approval.id).await, ApprovalDecision::Granted);
}

#[tokio::test]
async fn changed_code_after_transition_cannot_authorize_first_dispatch() {
    let f = Fixture::new().await;
    let approval = f.enter_gate().await;
    f.resolve(&approval).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    f.write_product("changed before first dispatch");
    let _ = f.orchestrator.advance_run(f.run.id).await;
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND stage_id=$2", f.run.id.to_string(), PREPARE),
        0
    );
    assert!(f.binding().await.consumed_transition_id.is_none());
}

#[tokio::test]
async fn altered_seed_or_manifest_cannot_commit_an_ordinary_decision() {
    let f = Fixture::new().await;
    let approval = f.enter_gate().await;
    let seed = Path::new(&f.run.artifact_root).join("proposals/current/proposal.md");
    let original = fs::read(&seed).unwrap();
    fs::write(&seed, "unreviewed replacement").unwrap();
    assert!(f.resolve(&approval).await.is_err());
    fs::write(&seed, original).unwrap();
    let op = continuations::links(&f.pool, &f.run.id.to_string())
        .await
        .unwrap()
        .incoming
        .unwrap();
    fs::write(op.manifest_ref.unwrap(), b"{}").unwrap();
    assert!(f.resolve(&approval).await.is_err());
    assert_eq!(f.decision(approval.id).await, ApprovalDecision::Requested);
}

#[tokio::test]
async fn rejection_refinement_and_new_review_create_a_new_gate_binding() {
    let mut f = Fixture::new().await;
    let historical_grant = domain::approval::Approval {
        stage_id: GATE.into(),
        decision: ApprovalDecision::Granted,
        requested_at: Utc::now() - chrono::Duration::days(1),
        decided_at: Some(Utc::now() - chrono::Duration::hours(1)),
        comment: Some("Historical grant is not this gate's authority".into()),
        expires_at: None,
        ..crate::test_records::test_approval(f.run.id)
    };
    approvals::insert(&f.pool, &historical_grant).await.unwrap();
    let first = f.enter_gate().await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(f.current_state().await.as_deref(), Some(GATE));
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent'", f.run.id.to_string()),
        0
    );
    let previous = f.binding().await;
    f.decide(&first, ApprovalResolutionDecision::Rejected)
        .await
        .unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(
        f.current_state().await.as_deref(),
        Some("state_5_proposal_refined")
    );
    let refinement = StageExecutionId::new();
    pg_test_support::execute!(&f.pool, "INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at,completed_at) VALUES ($1,$2,'state_5_proposal_refined','Refined','completed',0,1,$3,$4)", refinement.to_string(), f.run.id.to_string(), Utc::now().to_rfc3339(), Utc::now().to_rfc3339());
    let proposal = Path::new(&f.run.artifact_root).join("proposals/current/proposal.md");
    let mut content: Value = serde_json::from_slice(&fs::read(&proposal).unwrap()).unwrap();
    content["title"] = json!("Fresh refinement following rejection");
    f.output(
        refinement,
        "state_5_proposal_refined",
        "proposal_current",
        &proposal,
        &serde_json::to_vec(&content).unwrap(),
    )
    .await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    f.finish_review().await;
    let fault = repository::pg_fixture::WriteProbe::install(
        &f.pool,
        "publication_guards",
        "INSERT",
        "NEW.relation='run_continuation_approval_bindings'",
        "RAISE EXCEPTION 'later gate publication crash'",
    ).await.unwrap();
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    assert_eq!(f.binding().await.approval_id, previous.approval_id);
    fault.remove().await.unwrap();
    f.restart().await;
    Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
    Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
    let second = approvals::list_by_run(&f.pool, f.run.id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.decision == ApprovalDecision::Requested)
        .unwrap();
    assert_eq!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM approvals WHERE run_id=$1 AND decision='requested'", f.run.id.to_string()),
        1
    );
    let current = f.binding().await;
    assert_ne!(
        (first.id, &previous.stage_execution_id),
        (second.id, &current.stage_execution_id)
    );
    assert_eq!(current.generation, previous.generation + 1);
    assert_eq!(f.decision(first.id).await, ApprovalDecision::Rejected);
    assert!(f.resolve(&first).await.is_err());
    assert_eq!(f.decision(second.id).await, ApprovalDecision::Requested);
    f.resolve(&second).await.unwrap();
    assert_eq!(
        f.decision(historical_grant.id).await,
        ApprovalDecision::Granted
    );
}

#[tokio::test]
async fn successor_with_ordinary_fresh_grant_can_preview_a_linear_fork_from_its_seed() {
    let f = Fixture::new().await;
    f.grant_and_prepare().await;
    assert!(
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent'", f.run.id.to_string())
            > 0
    );
    let run = runs::find_by_id(&f.pool, f.run.id).await.unwrap().unwrap();
    assert_eq!(run.current_state.as_deref(), Some(PREPARE));
    let seed =
        db::repos::run_continuation_inputs::execution_seed(&f.pool, run.id, "proposal_current")
            .await
            .unwrap()
            .unwrap();
    let incoming = continuations::links(&f.pool, &run.id.to_string())
        .await
        .unwrap()
        .incoming
        .unwrap();
    pg_test_support::execute!(
        &f.pool,
        "UPDATE work_items SET status='completed',completed_at=$2 WHERE status IN ('running','pending') AND run_id=$1",
        run.id.to_string(),
        Utc::now().to_rfc3339()
    );
    pg_test_support::execute!(
        &f.pool,
        "UPDATE stage_executions SET status='blocked' WHERE run_id=$1 AND stage_id=$2",
        run.id.to_string(),
        PREPARE
    );
    runs::update_status(&f.pool, run.id, domain::run::RunStatus::Blocked)
        .await
        .unwrap();
    let before: i64 = pg_test_support::scalar!(&f.pool, "SELECT COUNT(*) FROM artifacts");
    let PreviewOutcome::Page { prepared, .. } = preview(
        &f.pool,
        repository::preview_input(
            run.id,
            run.delivery_configuration_json.clone().unwrap(),
            InputReference::CarriedInput {
                id: Uuid::parse_str(&seed.input_id).unwrap(),
            },
            None,
        ),
    )
    .await
    .unwrap() else {
        panic!("expected linear continuation preview")
    };
    let proposal = prepared
        .inputs()
        .iter()
        .find(|i| i.logical_name == "proposal_current")
        .unwrap();
    assert_eq!(
        proposal.reference,
        InputReference::CarriedInput {
            id: Uuid::parse_str(&seed.input_id).unwrap()
        }
    );
    assert_eq!(
        proposal.original_artifact_id.to_string(),
        seed.original_artifact_id
    );
    assert_eq!(
        proposal.ancestor_manifest_sha256,
        vec![ContentDigest::from_sha256_hex(incoming.manifest_sha256.as_deref().unwrap()).unwrap()]
    );
    assert_eq!(
        before,
        pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM artifacts")
    );
    assert!(continuations::links(&f.pool, &run.id.to_string())
        .await
        .unwrap()
        .outgoing
        .is_none());
}

#[tokio::test]
async fn rollout_preflight_rejects_external_forged_and_tampered_approval_snapshots() {
    use engine::rollout_contract_preflight::{
        implementation_run_start_rollout_contract_preflight as preflight,
        RolloutContractPreflightAction,
    };
    let f = Fixture::new().await;
    f.grant_and_prepare().await;
    let run = runs::find_by_id(&f.pool, f.run.id).await.unwrap().unwrap();
    let snapshot = db::repos::artifacts::list_by_run(&f.pool, run.id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "approved_proposal")
        .unwrap();
    let allowed = preflight(&f.pool, &run, Some(&snapshot)).await.unwrap();
    assert_eq!(
        allowed.action,
        RolloutContractPreflightAction::Allow,
        "rollout check failures: {:?}",
        allowed.check.failure_reasons,
    );
    let original = fs::read(&snapshot.file_path).unwrap();
    let external = f._temp.path().join("unrelated-proposal.json");
    fs::write(&external, &original).unwrap();
    let mut forged = snapshot.clone();
    forged.file_path = external.to_string_lossy().into_owned();
    assert!(preflight(&f.pool, &run, Some(&forged)).await.is_err());
    let mut changed_root = run.clone();
    changed_root.artifact_root = f._temp.path().to_string_lossy().into_owned();
    assert!(preflight(&f.pool, &changed_root, Some(&snapshot))
        .await
        .is_err());
    pg_test_support::execute!(
        &f.pool,
        "UPDATE artifacts SET stage_id=$1 WHERE id=$2",
        GATE,
        snapshot.id.to_string()
    );
    let old_gate = db::repos::artifacts::find_by_id(&f.pool, snapshot.id)
        .await
        .unwrap()
        .unwrap();
    assert!(preflight(&f.pool, &run, Some(&old_gate)).await.is_err());
    pg_test_support::execute!(
        &f.pool,
        "UPDATE artifacts SET stage_id=$1 WHERE id=$2",
        PREPARE,
        snapshot.id.to_string()
    );
    fs::write(&snapshot.file_path, b"tampered snapshot").unwrap();
    assert!(preflight(&f.pool, &run, Some(&snapshot)).await.is_err());
    fs::remove_file(&snapshot.file_path).unwrap();
    std::os::unix::fs::symlink(&external, &snapshot.file_path).unwrap();
    assert!(preflight(&f.pool, &run, Some(&snapshot)).await.is_err());
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;
