// boundary-no-op: waveaj-aj2 test-only consolidation and SQLite->PG drift cleanup; APIs and boundaries unchanged.
//! Provider-free ordinary approval integration against a real DB and Git checkout.

#[path = "p039_fixture/repository.rs"]
#[allow(dead_code)]
mod repository;
#[path = "p039_fixture/successor.rs"]
mod successor;

use chrono::Utc;
use db::repos::{approvals, run_continuation_approvals as bindings, run_continuations as continuations, runs, stages, workflow_outputs};
use domain::{
    approval::ApprovalDecision,
    commands::{ApprovalResolutionDecision, CallerContext, Command, ResolveApprovalCmd},
    ids::{RunId, StageExecutionId}, run::Run, run_carry_forward::ContentDigest,
};
use engine::run_carry_forward::{preview::{self as preview_types, preview, InputReference, PreviewOutcome}, read_verified_manifest, CarryForwardService, ServiceConfig};
use engine::{command_handler::CommandHandler, orchestrator::Orchestrator, work_queue::WorkQueue};
use serde_json::{json, Value};
use std::{fs, path::{Path, PathBuf}, sync::Arc};
use uuid::Uuid;

const REVIEW: &str = "state_4_proposal_reviewed";
const GATE: &str = "state_6_implementation_approval";
const PREPARE: &str = "state_7_implementation_started";
const REFINE: &str = "state_5_proposal_refined";
const HISTORY: &str = r#"{"status":"needs_code_fixes","matches_proposal":false,"missing_items":[],"extra_items":[],"defects":[{"owner":"human","description":"scope undecided"}],"required_fixes":["human decision"]}"#;

struct Fixture {
    _temp: tempfile::TempDir,
    pool: sqlx::PgPool,
    run: Run,
    orchestrator: Orchestrator,
    handler: CommandHandler,
    versioned: bool,
    seed: String,
}

/// A run stopped in implementation, before anyone continues it.
struct Source {
    temp: tempfile::TempDir,
    pool: sqlx::PgPool,
    run: RunId,
    owned: PathBuf,
    delivery: String,
    seed: String,
    proposal: InputReference,
    versioned: bool,
    /// Agents that finished their turn but can be reused.
    idle: std::collections::BTreeSet<String>,
                }

impl Source {

    async fn new(transport: &str, target: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let (root, owned) = (base.join("repo"), base.join("operations"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir(&owned).unwrap();
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        repository::copy_tree(&repo.join("examples/agents"), &root.join("examples/agents"));
        fs::create_dir_all(root.join("examples/workflows")).unwrap();
        // The source keeps the transport it was started with. It cannot
        // follow the default of new runs.
        let mut definition: serde_yaml::Value = serde_yaml::from_slice(
            &fs::read(repo.join("examples/workflows/workflow.yaml")).unwrap(),
        )
        .unwrap();
        definition["workflow"]["execution"]["artifact_transport"] = transport.into();
        let workflow = root.join("examples/workflows/current.yaml");
        fs::write(&workflow, serde_yaml::to_string(&definition).unwrap()).unwrap();
        let cat = root.join("examples/agents/agents.yaml");
        let plan = workflow::compiler::compile_for_new_run_v1(workflow.to_str().unwrap(), cat.to_str().unwrap()).unwrap().into_plan();
        let versioned = target == "versioned_api";
        definition["workflow"]["execution"]["artifact_transport"] = target.into();
        fs::write(&workflow, serde_yaml::to_string(&definition).unwrap()).unwrap();
        fs::write(root.join(".gitignore"), ".chainworks/\n").unwrap();
        fs::write(root.join("product.txt"), "base\n").unwrap();
        let contract_path = "control-plane/contracts/rollout/p039-rollout-contract.json";
        let contract: Value = serde_json::from_slice(&fs::read(repo.join(contract_path)).unwrap()).unwrap();
        let mut evidence_paths = vec![contract_path.to_owned(), contract["readback_fixture"].as_str().unwrap().to_owned()];
        evidence_paths.extend(contract["negative_fixtures"].as_object().unwrap().values().map(|p| p.as_str().unwrap().to_owned()));
        for path in evidence_paths {
            fs::create_dir_all(root.join(&path).parent().unwrap()).unwrap();
            fs::copy(repo.join(&path), root.join(path)).unwrap();
        }
        repository::commit_fixture_base(&root, "fixture base");
        let (pool, _) = repository::open_pool(&base.join("fixture.db")).await;
        let (run, idea) = (RunId::new(), Uuid::new_v4().to_string());
        let metadata = root.join(format!(".chainworks/runs/{run}"));
        fs::create_dir_all(&metadata).unwrap();
        let seed = json!({"title":"Continue bounded implementation work", "rollout_contract_v1":contract}).to_string();
        let (delivery, head) = (repository::delivery_json("fixture", &root, &owned), repository::git_head(&root));
        repository::seed_blocked_run(&pool, &idea, run, &root, &root, &metadata, metadata.to_str().unwrap(), &plan, &cat, &delivery, &head).await;
        let proposal = if transport == "versioned_api" {
            let ids = accept_records(&pool, run, &[("proposal_current", "proposal_current", &seed), ("audit_report", "audit_report_v1", HISTORY)]).await;
            ids[0]
        } else {
            let (path, id) = (metadata.join("proposals/current/proposal.md"), Uuid::new_v4());
            repository::write_mk(&path, seed.as_bytes());
        repository::insert_artifact(&pool, id, run, "historical", "fixture", "proposal_current", "proposal_current", &path, seed.as_bytes()).await;
            if versioned {
                let path = metadata.join("audit/proposal-vs-implementation.json");
                repository::write_mk(&path, HISTORY.as_bytes());
                repository::insert_artifact(&pool, Uuid::new_v4(), run, "historical", "fixture", "audit_report", "audit_report_v1", &path, HISTORY.as_bytes()).await;
            }
            id
        };
        Self { temp, pool, run, owned, delivery, seed, proposal: InputReference::Artifact { id: proposal }, versioned, idle: Default::default() }
    }

    async fn preview(&self) -> PreviewOutcome {
        preview_types::preview_with_idle(&self.pool, repository::preview_input(self.run, self.delivery.clone(), self.proposal.clone(), None), &self.idle).await.unwrap()
    }

    async fn prepared(&self) -> preview_types::PreparedPlan {
        match self.preview().await {
            PreviewOutcome::Page { prepared, .. } => prepared,
            held => panic!("{held:?}"),
        }
    }
}

/// Accept API outputs of a stopped run the way its earlier stages did.
async fn accept_records(pool: &sqlx::PgPool, run: RunId, outputs: &[(&str, &str, &str)]) -> Vec<Uuid> {
    let stage = StageExecutionId::new();
    let now = Utc::now().to_rfc3339();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at) VALUES ($1,$2,$3,'Earlier work','running',0,1,$4)")
        .bind(stage.to_string()).bind(run.to_string()).bind(REFINE).bind(&now).execute(pool).await.unwrap();
        let stage_id = stage.to_string();
    let bodies = outputs.iter().map(|(name, _, body)| (name.to_string(), body.to_string())).collect();
    let schemas: serde_json::Map<_, _> = outputs.iter().map(|(name, contract, _)| (name.to_string(), json!([contract, "json"]))).collect();
    let request = workflow_outputs::CommitOutputs {
        run_id: run, stage_execution_id: &stage_id, agent_execution_id: None,
        expected_generation: workflow_outputs::current_generation(pool, run).await.unwrap(),
        idempotency_key: &stage_id, inputs: &[], outputs: &bodies,
    };
    let prepared = workflow_outputs::prepare(pool, &request).await.unwrap();
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await.unwrap();
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await.unwrap();
    workflow_outputs::native::index_artifacts(&mut tx, &run.to_string(), generation, &Value::Object(schemas)).await.unwrap();
    tx.commit().await.unwrap();
    pg_test_support::execute!(pool, "UPDATE stage_executions SET status='completed',completed_at=$2 WHERE id=$1", stage_id, now);
    let listed = db::repos::artifacts::list_by_run(pool, run).await.unwrap();
    outputs.iter().map(|(name, ..)| listed.iter().find(|a| a.name == *name).unwrap().id.0).collect()
}

struct PromptFixtureAdapter {
    provider: String,
    script: PathBuf,
    marker: PathBuf,
    fail_session_new: bool,
    /// Logical outputs returned through the Forge API.
    replies: Value,
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for PromptFixtureAdapter {
    fn provider_name(&self) -> &str {
        &self.provider
    }

    fn prepare_launch_spec(&self, req: &acp::ExecutionRequest, _: &mut acp::adapters::LaunchResourceGuard) -> anyhow::Result<acp::adapters::AcpLaunchSpec> {
        anyhow::ensure!(
            !req.expected_outputs.iter().any(|o| o.output_name == "approved_proposal")
                && !req.expected_output_paths.iter().any(|p| Path::new(p).ends_with("proposals/approved/proposal.md")),
            "P039 engine snapshot must not be requested as a provider-written output"
        );
        Ok(acp::adapters::AcpLaunchSpec::new("/usr/bin/python3")
            .with_arg(self.script.to_string_lossy()).with_arg(self.marker.to_string_lossy())
            .with_arg(serde_json::to_string(&req.expected_output_paths)?)
            .with_arg(if self.fail_session_new { "fail" } else { "ok" })
            .with_arg(self.replies.to_string()))
    }

    fn prepare_session_new_spec(&self, _: &acp::ExecutionRequest) -> anyhow::Result<acp::adapters::AcpSessionNewSpec> {
        Ok(acp::adapters::AcpSessionNewSpec::new("fixture", "default"))
    }
}

impl Fixture {
    async fn execute_queued_preparation(&mut self) -> PathBuf {
        Box::pin(self.execute_preparation(false)).await
    }

    async fn fail_binding_insert(&self, msg: &'static str) -> db::test_postgres::WriteProbe {
        db::test_postgres::WriteProbe::install(
            &self.pool,
            "publication_guards",
            "INSERT",
            "NEW.relation='run_continuation_approval_bindings'",
            match msg {
                "crash before binding publication" => "RAISE EXCEPTION 'crash before binding publication'",
                "later gate publication crash" => "RAISE EXCEPTION 'later gate publication crash'",
                _ => unreachable!(),
            },
        )
        .await
        .unwrap()
    }

    async fn execute_preparation(&mut self, fail_session_new: bool) -> PathBuf {
        Box::pin(self.execute_next(fail_session_new, json!({}))).await
    }

    /// The blocks that one queued agent received over the wire.
    async fn exchange(&mut self, replies: Value) -> Vec<Value> {
        let marker = Box::pin(self.execute_next(false, replies)).await;
        let sent = fs::read(marker).expect("the prompt must reach the provider");
        let blocks: Vec<Value> = serde_json::from_slice(&sent).unwrap();
        blocks[1..].iter().map(|block| {
            let block: Value = serde_json::from_str(block["text"].as_str().unwrap()).unwrap();
            block["forge_workflow_input"].clone()
        }).chain([blocks[0]["text"].clone()]).collect()
    }

    async fn execute_next(&mut self, fail_session_new: bool, replies: Value) -> PathBuf {
        let (marker, acp) = Box::pin(self.execute_open(fail_session_new, replies)).await;
        acp.close_all_sessions().await;
        marker
    }

    /// Run one queued agent and leave its session as the executor left it.
    async fn execute_open(&mut self, fail_session_new: bool, replies: Value) -> (PathBuf, Arc<acp::AcpRuntimeManager>) {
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
        fs::write(&script, r#"import json, pathlib, sys, time, uuid
session = str(uuid.uuid4())
marker = pathlib.Path(sys.argv[1])
outputs = json.loads(sys.argv[2])
replies = json.loads(sys.argv[4])
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get('method')
    result = {}
    if method == 'initialize':
        result = {'protocolVersion': 1, 'agentCapabilities': {'mcpCapabilities': {'http': True}}}
    elif method == 'session/new':
        if sys.argv[3] == 'fail':
            print(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'error': {'code': -32603, 'message': 'fixture interrupted before prompt'}}), flush=True)
            break
        result = {'sessionId': session}
    elif method == 'session/prompt':
        marker.write_text(json.dumps(msg['params']['prompt']))
        for output in outputs:
            path = pathlib.Path(output)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('tasks: []\n' if path.suffix == '.yaml' else 'Implement the freshly approved proposal\n')
        if replies:
            print(json.dumps({'jsonrpc': '2.0', 'method': 'session/update', 'params': {'sessionId': session, 'update': {
                'sessionUpdate': 'agent_message_chunk', 'content': {'type': 'text', 'text': json.dumps({'CHAINWORKS_OUTPUT': replies})}}}}), flush=True)
        result = {'stopReason': 'end_turn', 'sessionId': session}
    if 'id' in msg:
        print(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': result}), flush=True)
if marker.with_name('leaves_slowly').exists():
    time.sleep(2.5)
marker.with_name('left').write_text('')
"#).unwrap();
        let acp = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(PromptFixtureAdapter { provider, script, marker: marker.clone(), fail_session_new, replies })]));
        self.restart().await;
        let (events, queue) = (engine::event_bus::new_bus(64), WorkQueue::new(self.pool.clone()));
        let orchestrator = Arc::new(Orchestrator::new(
            self.pool.clone(),
            events.clone(),
            WorkQueue::new(self.pool.clone()),
        ));
        let executor = engine::executor::BackgroundExecutor::new(self.pool.clone(), queue, orchestrator, acp.clone(), events);
        // The production due-query deliberately rounds back one second.
        // Poll the ordinary worker rather than rewriting scheduling state.
        let due_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let processed = tokio::time::timeout(std::time::Duration::from_secs(60), async {
            loop {
                match Box::pin(executor.process_next_item()).await {
                    Ok(false) => {
                        assert!(tokio::time::Instant::now() < due_deadline, "ordinary InvokeAgent must become due within five seconds");
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    result => break result,
                }
            }
        }).await;
        let processed = processed.expect("ordinary InvokeAgent must finish the local protocol within sixty seconds");
        match processed {
            Ok(processed) => assert!(processed),
            Err(error) => {
                let detail = format!("{error:#}");
                assert!(detail.contains("stale_approval_binding") || detail.contains("artifact_provenance_invalid") || (fail_session_new && detail.contains("fixture interrupted before prompt")), "unexpected executor failure: {detail}");
            }
        }
        (marker, acp)
    }

    async fn restart(&mut self) {
        let path = fs::canonicalize(self._temp.path()).unwrap().join("fixture.db");
        // A PostgreSQL owner has a single lease. Close it before recovery and
        // rebuild every client against the reopened pool and its shared writer.
        self.pool.close().await;
        let (pool, _writer) = repository::open_pool(&path).await;
        let events = engine::event_bus::new_bus(32);
        self.orchestrator = Orchestrator::new(pool.clone(),
            events.clone(), WorkQueue::new(pool.clone())
        );
        self.handler = CommandHandler::new(pool.clone(), events, WorkQueue::new(pool.clone()));
        self.pool = pool;
    }

    async fn new() -> Self {
        Self::activated(Source::new("files", "files").await).await
    }

    /// The source stopped under the file transport, its successor uses the API.
    async fn versioned() -> Self {
        Self::activated(Source::new("files", "versioned_api").await).await
    }

    async fn activated(source: Source) -> Self {
        let prepared = source.prepared().await;
        let Source { temp, pool, run, owned, seed, versioned, .. } = source;
        let op = successor::prepare(&pool, run, prepared, owned, "approval-test", "fixture").await;
        assert_eq!(op.phase, "prepared", "{op:?}");
        let manifest = read_verified_manifest(&op).await.unwrap();
        let (run, events) = (successor::activate(&pool, &op, &manifest).await, engine::event_bus::new_bus(128));
        Self {
            _temp: temp,
            orchestrator: Orchestrator::new(pool.clone(), events.clone(), WorkQueue::new(pool.clone())),
            handler: CommandHandler::new(pool.clone(), events, WorkQueue::new(pool.clone())),
            pool, run, versioned, seed,
        }
    }

    async fn enter_gate(&self) -> domain::approval::Approval {
        self.finish_review().await;
        self.enter_open_gate().await
    }

    async fn enter_open_gate(&self) -> domain::approval::Approval {
        self.orchestrator.advance_run(self.run.id).await.unwrap();
        if self.versioned {
            // A daemon restart delivers the checkpoint that admits direct grants.
            db::session_store::reconcile_progress(&self.pool).await.unwrap();
        }
        approvals::list_by_run(&self.pool, self.run.id).await.unwrap().into_iter().find(|a| a.stage_id == GATE && a.decision == ApprovalDecision::Requested).unwrap()
    }

    async fn record(&self, name: &str) -> Option<workflow_outputs::OutputVersion> {
        let head = workflow_outputs::current_generation(&self.pool, self.run.id).await.unwrap();
        workflow_outputs::read_at(&self.pool, self.run.id, name, head).await.unwrap()
    }

    async fn queued(&self) -> Vec<Value> {
        let rows: Vec<String> = sqlx::query_scalar("SELECT payload_json FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND status='pending' ORDER BY created_at")
            .bind(self.run.id.to_string()).fetch_all(&self.pool).await.unwrap();
        rows.iter().map(|row| serde_json::from_str(row).unwrap()).collect()
    }

    /// One routed reviewer answers through the API. Returns its output name,
    /// the records it received and its prompt.
    async fn first_review(&mut self) -> (String, Vec<Value>, String) {
        let (output, review) = self.queue_one_reviewer(true).await;
        let mut received = self.exchange(json!({&output: review})).await;
        let prompt = received.pop().unwrap().as_str().unwrap().to_owned();
        (output, received, prompt)
    }

    /// Leave one reviewer in the queue. Returns its output and an accepted answer.
    async fn queue_one_reviewer(&mut self, reusable: bool) -> (String, Value) {
        self.orchestrator.advance_run(self.run.id).await.unwrap();
        let reviewer = self.queued().await.into_iter().find(|item| item["session_reuse_scope"].is_string() == reusable).unwrap();
        pg_test_support::execute!(&self.pool, "UPDATE work_items SET status='completed',completed_at=$2 WHERE run_id=$1 AND kind='invoke_agent' AND forge.field(payload_json,'$.task_name')<>$3",
            self.run.id.to_string(), Utc::now().to_rfc3339(), reviewer["task_name"].as_str().unwrap());
        let output = reviewer["task_outputs"][0].as_str().unwrap().to_owned();
        let review = json!({"agent_id":reviewer["agent_id"],"role":"reviewer","score":9,"decision":"pass","verdict":"pass","summary":"ready","issues":[],"blocking_issues":[],"non_blocking_issues":[],"suggestions":[],"assumptions":[]});
        (output, review)
    }

    /// Route the real reviewers, then settle their stage with an accepted verdict.
    async fn finish_versioned_review(&self) {
        self.orchestrator.advance_run(self.run.id).await.unwrap();
        assert!(!self.queued().await.is_empty());
        self.settle_versioned_review().await;
    }

    async fn settle_versioned_review(&self) {
        let stage = stages::list_by_run(&self.pool, self.run.id).await.unwrap().into_iter().filter(|s| s.stage_id == REVIEW).last().unwrap();
        pg_test_support::execute!(&self.pool, "UPDATE work_items SET status='completed',completed_at=$2 WHERE run_id=$1 AND status='pending'", self.run.id.to_string(), Utc::now().to_rfc3339());
        let summary = json!({"average_score":10,"aggregate_score":10,"min_individual_score":10,"blocker_count":0,"blocking_issues":[],"summary":"Fresh review passed","pass":true});
        let backlog = json!({"review_pass_id":stage.id.to_string(),"source_proposal_artifact":"proposal_current","items":[]});
        workflow_outputs::commit(&self.pool, &workflow_outputs::CommitOutputs {
            run_id: self.run.id, stage_execution_id: &stage.id.to_string(), agent_execution_id: None,
            expected_generation: workflow_outputs::current_generation(&self.pool, self.run.id).await.unwrap(),
            idempotency_key: &format!("fixture:review:{}", stage.id), inputs: &["proposal_current".into()],
            outputs: &[("proposal_review_summary", summary), ("score_lift_backlog", backlog), ("review_corpus_bundle_v2", json!({})), ("proposal_fact_digest", json!({}))]
                .map(|(name, body)| (name.to_owned(), body.to_string())).into(),
        }).await.unwrap();
        stages::settle(&self.pool, stage.id, domain::stage::StageSettlementKind::Completed, Utc::now()).await.unwrap();
        self.orchestrator.advance_run(self.run.id).await.unwrap();
        assert_eq!(self.current_state().await.as_deref(), Some(GATE));
    }

    async fn finish_review(&self) {
        assert_eq!(self.current_state().await.as_deref(), Some(REVIEW));
        if self.versioned {
            return self.finish_versioned_review().await;
        }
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
        self.output(stage, REVIEW, "proposal_review_summary", &path, &bytes).await;
        self.orchestrator.advance_run(self.run.id).await.unwrap();
        assert_eq!(self.current_state().await.as_deref(), Some(GATE));
    }

    async fn output(&self, stage: StageExecutionId, logical_stage: &str, name: &str, path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        let (agent, now) = (Uuid::new_v4(), Utc::now().to_rfc3339());
        sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,owner_id,agent_id,status,provider,started_at,completed_at) VALUES ($1,$2,$2,'lead_orchestrator','completed','fixture',$3,$4)")
            .bind(agent.to_string()).bind(stage.to_string()).bind(&now).bind(&now).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO agent_execution_runtime_facts(agent_execution_id,output_settlement,valid_required_outputs,created_at,updated_at) VALUES ($1,'valid_outputs_from_completed_execution',1,$2,$3)")
            .bind(agent.to_string()).bind(&now).bind(&now).execute(&self.pool).await.unwrap();
        sqlx::query("INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,agent_execution_id,created_at) VALUES ($1,$2,$3,'lead_orchestrator',$4,$5,'json',$6,$7,$8,'fixture',$9,$10)")
            .bind(Uuid::new_v4().to_string()).bind(self.run.id.to_string()).bind(logical_stage).bind(name).bind(name)
            .bind(path.to_str().unwrap()).bind(ContentDigest::of(bytes).as_str().trim_start_matches("sha256:")).bind(bytes.len() as i64).bind(agent.to_string()).bind(now).execute(&self.pool).await.unwrap();
    }

    async fn resolve(&self, approval: &domain::approval::Approval) -> anyhow::Result<engine::command_handler::Commanded> {
        self.decide(approval, ApprovalResolutionDecision::Approved).await
    }

    async fn decide(&self, approval: &domain::approval::Approval, decision: ApprovalResolutionDecision) -> anyhow::Result<engine::command_handler::Commanded> {
        self.handler.handle(
            Command::ResolveApproval(ResolveApprovalCmd {
                run_id: self.run.id, stage_id: GATE.into(), approval_id: approval.id, decision,
                rationale: Some("Fresh review accepted".into()), idempotency_key: None, request_id: Some(Uuid::new_v4().to_string()),
                request_version: None,
                bundle_sha256: None,
            }),
            CallerContext::mcp("operator", &domain::PrincipalClass::Operator, "approvals.resolve"),
        ).await
    }

    fn write_product(&self, content: &str) {
        fs::write(Path::new(self.run.worktree_root.as_deref().unwrap()).join("product.txt"), content).unwrap();
    }
    async fn binding(&self) -> bindings::BindingRecord { bindings::current(&self.pool, self.run.id, GATE).await.unwrap().unwrap() }
    async fn current_state(&self) -> Option<String> { runs::find_by_id(&self.pool, self.run.id).await.unwrap().unwrap().current_state }
    async fn decision(&self, id: domain::ids::ApprovalId) -> ApprovalDecision { approvals::find_by_id(&self.pool, id).await.unwrap().unwrap().decision }
    async fn planner_snapshot(&self) -> Value {
        serde_json::to_value(engine::run_carry_forward::WorkspacePlanner::preview(Path::new(self.run.worktree_root.as_deref().unwrap()), Default::default()).await.unwrap()).unwrap()
    }

    async fn run_count(&self, query: &'static str) -> i64 {
        pg_test_support::scalar!(i64; &self.pool, query, self.run.id.to_string())
    }

    /// Stop this run in implementation, before anyone continues it.
    async fn blocked(self) -> Source {
        let run = runs::find_by_id(&self.pool, self.run.id).await.unwrap().unwrap();
        let state = run.current_state.clone().unwrap();
        pg_test_support::execute!(&self.pool, "UPDATE work_items SET status='completed',completed_at=$2 WHERE status IN ('running','pending') AND run_id=$1", run.id.to_string(), Utc::now().to_rfc3339());
        pg_test_support::execute!(&self.pool, "UPDATE stage_executions SET status='blocked' WHERE run_id=$1 AND stage_id=$2", run.id.to_string(), state);
        runs::update_status(&self.pool, run.id, domain::run::RunStatus::Blocked).await.unwrap();
        let seed = db::repos::run_continuation_inputs::execution_seed(&self.pool, run.id, "proposal_current").await.unwrap().unwrap();
        Source {
            owned: fs::canonicalize(self._temp.path()).unwrap().join("operations"),
            temp: self._temp, pool: self.pool, run: run.id, seed: self.seed, versioned: self.versioned,
            delivery: run.delivery_configuration_json.unwrap(),
            proposal: InputReference::CarriedInput { id: Uuid::parse_str(&seed.input_id).unwrap() },
            idle: Default::default(),
        }
    }

    async fn grant_and_prepare(&self) -> domain::approval::Approval {
        let approval = self.enter_gate().await;
        self.resolve(&approval).await.unwrap();
        Box::pin(self.orchestrator.advance_run(self.run.id)).await.unwrap();
        Box::pin(self.orchestrator.advance_run(self.run.id)).await.unwrap();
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
    let stage = stages::find_by_id(&f.pool, binding.stage_execution_id.parse().unwrap()).await.unwrap().unwrap();
    assert_eq!(stage.status, domain::stage::StageStatus::WaitingApproval);
    f.write_product("changed after review");
    assert!(f.resolve(&approval).await.is_err());
    assert_eq!(f.decision(approval.id).await, ApprovalDecision::Requested);
}

#[tokio::test]
async fn ordinary_waiting_gate_repairs_atomic_creation_gap_after_restart() {
    let mut f = Fixture::new().await;
    f.finish_review().await;
    let probe = f.fail_binding_insert("crash before binding publication").await;
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    assert!(approvals::list_by_run(&f.pool, f.run.id).await.unwrap().is_empty());
    assert!(bindings::current(&f.pool, f.run.id, GATE).await.unwrap().is_none());
    let waiting = stages::list_by_run(&f.pool, f.run.id).await.unwrap().into_iter().find(|s| s.stage_id == GATE).unwrap();
    assert_eq!(waiting.status, domain::stage::StageStatus::WaitingApproval);
    probe.remove().await.unwrap();
    f.restart().await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    let approvals = approvals::list_by_run(&f.pool, f.run.id).await.unwrap();
    assert_eq!((approvals.len(), &approvals[0].decision), (1, &ApprovalDecision::Requested));
    let binding = f.binding().await;
    assert_eq!((binding.stage_execution_id, binding.approval_id), (waiting.id.to_string(), approvals[0].id.to_string()));
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(approvals::list_by_run(&f.pool, f.run.id).await.unwrap().len(), 1);
    f.resolve(&approvals[0]).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert!(f.binding().await.consumed_transition_id.is_some());
    assert!(f.run_count("SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent'").await > 0);
}

#[tokio::test]
async fn ordinary_waiting_gate_holds_inconsistent_existing_binding() {
    let f = Fixture::new().await;
    let approval = f.enter_gate().await;
    let before = f.binding().await;
    f.write_product("unreviewed change");
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    let after = f.binding().await;
    assert_eq!((after.approval_id, after.generation), (before.approval_id, before.generation));
    assert_eq!(f.decision(approval.id).await, ApprovalDecision::Requested);
}

#[tokio::test]
async fn ordinary_grant_transitions_and_first_dispatch_consumes_entry_once() {
    let mut f = Fixture::new().await;
    let approval = f.enter_gate().await;
    f.resolve(&approval).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(f.current_state().await.as_deref(), Some(PREPARE));
    assert!(f.binding().await.consumed_transition_id.is_none());
    let snapshot_path = Path::new(&f.run.artifact_root).join("proposals/approved/proposal.md");
    let before = f.planner_snapshot().await;
    fs::create_dir_all(snapshot_path.parent().unwrap()).unwrap();
    fs::write(&snapshot_path, b"unregistered approved proposal").unwrap();
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    assert_eq!(f.run_count("SELECT COUNT(*) FROM artifacts WHERE run_id=$1 AND name='approved_proposal'").await, 0);
    assert_eq!(f.run_count("SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent'").await, 0);
    fs::remove_file(&snapshot_path).unwrap();
    assert_eq!(before, f.planner_snapshot().await);
    let retry = Box::pin(f.orchestrator.advance_run(f.run.id)).await;
    assert_eq!(before, f.planner_snapshot().await);
    retry.unwrap();
    assert!(f.binding().await.consumed_transition_id.is_some());
    assert!(engine::run_carry_forward::approval::consumed_entry_evidence(&f.pool, f.run.id).await.unwrap().is_some());
    let queued: i64 = pg_test_support::scalar!(
        &f.pool,
        "SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND stage_id=$2",
        f.run.id.to_string(),
        PREPARE
    );
    assert!(queued > 0);
    for (stage, task) in [(PREPARE, "another_task"), (REVIEW, "freeze_approved_proposal_and_prepare_worktree")] {
        assert!(!engine::run_carry_forward::approval::owns_preparation_snapshot(&f.pool, f.run.id, stage, task).await.unwrap());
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
        f.run_count("SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent' AND forge.field(payload_json,'$.agent_id')='code_writer'").await,
        1
    );
    assert_eq!(
        f.run_count("SELECT COUNT(*) FROM artifacts WHERE run_id=$1 AND name='approved_proposal' AND provider='engine'").await,
        1
    );
    assert_eq!(f.binding().await.consumed_transition_id, started.consumed_transition_id);
}

#[tokio::test]
async fn queued_but_unclaimed_preparation_rechecks_code_and_snapshot_identity_bytes() {
    for change in ["code", "snapshot_bytes", "snapshot_identity"] {
        let mut f = Fixture::new().await;
        f.grant_and_prepare().await;
        if change == "snapshot_identity" {
            let snapshot = f.binding().await.snapshot_artifact_id.unwrap();
            pg_test_support::execute!(&f.pool, "UPDATE artifacts SET is_pinned=0 WHERE id=$1", &snapshot);
            pg_test_support::execute!(&f.pool, "INSERT INTO artifacts(id,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,is_pinned,created_at) SELECT $1,run_id,stage_id,agent_id,name,contract_id,format,file_path,checksum_sha256,size_bytes,provider,1,created_at FROM artifacts WHERE id=$2", Uuid::new_v4().to_string(), snapshot);
        } else if change == "snapshot_bytes" {
            fs::write(Path::new(&f.run.artifact_root).join("proposals/approved/proposal.md"), "changed after enqueue, before claim").unwrap();
        } else { f.write_product("changed after enqueue, before claim"); }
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
    assert!(engine::run_carry_forward::approval::consumed_entry_evidence(&f.pool, f.run.id).await.is_err());
    assert!(f.binding().await.first_execution_started_at.is_none());
}

#[tokio::test]
async fn prompt_sink_failure_does_not_turn_admission_into_started_authority() {
    let mut f = Fixture::new().await;
    f.grant_and_prepare().await;
    let probe = db::test_postgres::WriteProbe::install(
        &f.pool,
        "publication_guards",
        "UPDATE",
        "NEW.relation='run_continuation_approval_bindings' AND (NEW.facts->>'first_execution_started_at') IS DISTINCT FROM (OLD.facts->>'first_execution_started_at')",
        "RAISE EXCEPTION 'started evidence unavailable'",
    ).await.unwrap();
    assert!(Box::pin(f.execute_queued_preparation()).await.exists());
    let binding = f.binding().await;
    assert!(binding.first_execution_id.is_some() && binding.first_execution_started_at.is_none());
    probe.remove().await.unwrap();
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
    let op = continuations::links(&f.pool, &f.run.id.to_string()).await.unwrap().incoming.unwrap();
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
    f.decide(&first, ApprovalResolutionDecision::Rejected).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(f.current_state().await.as_deref(), Some("state_5_proposal_refined"));
    let refinement = StageExecutionId::new();
    pg_test_support::execute!(&f.pool, "INSERT INTO stage_executions(id,run_id,stage_id,label,status,iteration,attempt_number,started_at,completed_at) VALUES ($1,$2,'state_5_proposal_refined','Refined','completed',0,1,$3,$4)", refinement.to_string(), f.run.id.to_string(), Utc::now().to_rfc3339(), Utc::now().to_rfc3339());
    let proposal = Path::new(&f.run.artifact_root).join("proposals/current/proposal.md");
    let mut content: Value = serde_json::from_slice(&fs::read(&proposal).unwrap()).unwrap();
    content["title"] = json!("Fresh refinement following rejection");
    f.output(refinement, "state_5_proposal_refined", "proposal_current", &proposal, &serde_json::to_vec(&content).unwrap()).await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    f.finish_review().await;
    let probe = f.fail_binding_insert("later gate publication crash").await;
    assert!(f.orchestrator.advance_run(f.run.id).await.is_err());
    assert_eq!(f.binding().await.approval_id, previous.approval_id);
    probe.remove().await.unwrap();
    f.restart().await;
    Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
    Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
    let second = approvals::list_by_run(&f.pool, f.run.id).await.unwrap().into_iter().find(|a| a.decision == ApprovalDecision::Requested).unwrap();
    assert_eq!(pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM approvals WHERE run_id=$1 AND decision='requested'", f.run.id.to_string()), 1);
    let current = f.binding().await;
    assert_ne!((first.id, &previous.stage_execution_id), (second.id, &current.stage_execution_id));
    assert_eq!((current.generation, f.decision(first.id).await, f.decision(second.id).await), (previous.generation + 1, ApprovalDecision::Rejected, ApprovalDecision::Requested));
    assert!(f.resolve(&first).await.is_err());
    f.resolve(&second).await.unwrap();
    assert_eq!(f.decision(historical_grant.id).await, ApprovalDecision::Granted);
}

#[tokio::test]
async fn successor_with_ordinary_fresh_grant_can_preview_a_linear_fork_from_its_seed() {
    let f = Fixture::new().await;
    f.grant_and_prepare().await;
    assert!(f.run_count("SELECT COUNT(*) FROM work_items WHERE run_id=$1 AND kind='invoke_agent'").await > 0);
    let run = runs::find_by_id(&f.pool, f.run.id).await.unwrap().unwrap();
    assert_eq!(run.current_state.as_deref(), Some(PREPARE));
    let seed = db::repos::run_continuation_inputs::execution_seed(&f.pool, run.id, "proposal_current").await.unwrap().unwrap();
    let incoming = continuations::links(&f.pool, &run.id.to_string()).await.unwrap().incoming.unwrap();
    pg_test_support::execute!(&f.pool, "UPDATE work_items SET status='completed',completed_at=$2 WHERE status IN ('running','pending') AND run_id=$1", run.id.to_string(), Utc::now().to_rfc3339());
    pg_test_support::execute!(&f.pool, "UPDATE stage_executions SET status='blocked' WHERE run_id=$1 AND stage_id=$2", run.id.to_string(), PREPARE);
    runs::update_status(&f.pool, run.id, domain::run::RunStatus::Blocked).await.unwrap();
    let before: i64 = pg_test_support::scalar!(&f.pool, "SELECT COUNT(*) FROM artifacts");
    let PreviewOutcome::Page { prepared, .. } = preview(&f.pool, repository::preview_input(run.id, run.delivery_configuration_json.clone().unwrap(), InputReference::CarriedInput { id: Uuid::parse_str(&seed.input_id).unwrap() }, None)).await.unwrap() else {
        panic!("expected linear continuation preview")
    };
    let proposal = prepared.inputs().iter().find(|i| i.logical_name == "proposal_current").unwrap();
    assert_eq!((&proposal.reference, proposal.original_artifact_id.to_string(), &proposal.ancestor_manifest_sha256), (&InputReference::CarriedInput { id: Uuid::parse_str(&seed.input_id).unwrap() }, seed.original_artifact_id, &vec![ContentDigest::from_sha256_hex(incoming.manifest_sha256.as_deref().unwrap()).unwrap()]));
    assert_eq!(before, pg_test_support::scalar!(i64; &f.pool, "SELECT COUNT(*) FROM artifacts"));
    assert!(continuations::links(&f.pool, &run.id.to_string()).await.unwrap().outgoing.is_none());
}

#[tokio::test]
async fn rollout_preflight_rejects_external_forged_and_tampered_approval_snapshots() {
    use engine::rollout_contract_preflight::{implementation_run_start_rollout_contract_preflight as preflight, RolloutContractPreflightAction};
    let f = Fixture::new().await;
    f.grant_and_prepare().await;
    let run = runs::find_by_id(&f.pool, f.run.id).await.unwrap().unwrap();
    let snapshot = db::repos::artifacts::list_by_run(&f.pool, run.id).await.unwrap().into_iter().find(|a| a.name == "approved_proposal").unwrap();
    let allowed = preflight(&f.pool, &run, Some(&snapshot)).await.unwrap();
    assert_eq!(
        allowed.action, RolloutContractPreflightAction::Allow,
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
    assert!(preflight(&f.pool, &changed_root, Some(&snapshot)).await.is_err());
    pg_test_support::execute!(&f.pool, "UPDATE artifacts SET stage_id=$1 WHERE id=$2", GATE, snapshot.id.to_string());
    let old_gate = db::repos::artifacts::find_by_id(&f.pool, snapshot.id).await.unwrap().unwrap();
    assert!(preflight(&f.pool, &run, Some(&old_gate)).await.is_err());
    pg_test_support::execute!(&f.pool, "UPDATE artifacts SET stage_id=$1 WHERE id=$2", PREPARE, snapshot.id.to_string());
    fs::write(&snapshot.file_path, b"tampered snapshot").unwrap();
    assert!(preflight(&f.pool, &run, Some(&snapshot)).await.is_err());
    fs::remove_file(&snapshot.file_path).unwrap();
    std::os::unix::fs::symlink(&external, &snapshot.file_path).unwrap();
    assert!(preflight(&f.pool, &run, Some(&snapshot)).await.is_err());
}

/// The API has no intermediate files, so the carried proposal becomes the
/// successor's first accepted record before its fresh review is routed.
#[tokio::test]
async fn versioned_successor_routes_a_fresh_review_of_the_carried_proposal() {
    let mut f = Fixture::versioned().await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    let carried = f.record("proposal_current").await.expect("the carried proposal must be an accepted record");
    assert_eq!((carried.content.as_str(), carried.stage_id.as_str(), &carried.agent_execution_id), (f.seed.as_str(), REVIEW, &None));
    let indexed: Vec<_> = db::repos::artifacts::list_by_run(&f.pool, f.run.id).await.unwrap().into_iter().filter(|a| a.name == "proposal_current").collect();
    assert_eq!(indexed.len(), 1, "the accepted seed must be listed once");
    // It is installed input, never a provider's output.
    assert_eq!((indexed[0].agent_id.as_str(), indexed[0].contract_id.as_str(), &indexed[0].agent_execution_id), ("system", "proposal_current", &None));
    assert_eq!(indexed[0].checksum_sha256.as_deref(), Some(carried.sha256.as_str()));
    let run = runs::find_by_id(&f.pool, f.run.id).await.unwrap().unwrap();
    let plan = workflow::compiler::compile_from_snapshot_json(run.workflow_snapshot_json.as_deref().unwrap(), run.catalog_snapshot_json.as_deref().unwrap(), run.agent_catalog_yaml_path.as_deref().unwrap()).unwrap();
    assert!(matches!(engine::run_carry_forward::inputs::output_for_predicate(&f.pool, &run, &plan, "proposal_current").await.unwrap(), engine::run_carry_forward::inputs::OutputResolution::Missing), "a carried proposal is not a fresh output");
    let reviewers = f.queued().await;
    assert!(!reviewers.is_empty() && reviewers.iter().all(|r| r["task_name"].as_str().unwrap().starts_with("dynamic_review_")));
    assert!(approvals::list_by_run(&f.pool, f.run.id).await.unwrap().is_empty());
    f.restart().await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(f.record("proposal_current").await.unwrap().generation, carried.generation);
    assert_eq!(f.queued().await.len(), reviewers.len());
}

#[tokio::test]
async fn versioned_successor_never_accepts_an_altered_carried_proposal() {
    let f = Fixture::versioned().await;
    let seed = Path::new(&f.run.artifact_root).join("proposals/current/proposal.md");
    fs::write(&seed, "unreviewed replacement").unwrap();
    let error = f.orchestrator.advance_run(f.run.id).await.unwrap_err();
    assert!(format!("{error:#}").contains("artifact_provenance_invalid"), "{error:#}");
    assert!(f.record("proposal_current").await.is_none() && f.queued().await.is_empty());
}

#[tokio::test]
async fn versioned_reviewer_receives_the_carried_proposal_and_labelled_history() {
    let mut f = Fixture::versioned().await;
    let (output, received, prompt) = f.first_review().await;
    let named = |name: &str| received.iter().find(|block| block["name"] == name).cloned();
    assert_eq!(named("proposal_current").unwrap()["content"], f.seed);
    let history: Value = serde_json::from_str(named("carry_forward_references/0").expect("history must be delivered")["content"].as_str().unwrap()).unwrap();
    assert_eq!((&history["authority"], &history["references"][0]["content"]), (&json!("none"), &json!(HISTORY)));
    // The stopped run's brief is not carried, and the reviewer is told so.
    assert!(named("idea_brief").is_none());
    assert!(prompt.contains("### Carry-Forward Context") && prompt.contains("`idea_brief` (no current provider output"), "{prompt}");
    assert!(f.record(&output).await.is_some(), "the review must be accepted");
}

/// Claude and Codex take two to three seconds to leave. Until then nobody else
/// may work in the directory, and the files of the session are not removed.
#[tokio::test]
async fn versioned_reviewer_has_left_when_its_work_is_settled() {
    let mut f = Fixture::versioned().await;
    let (output, review) = f.queue_one_reviewer(false).await;
    fs::write(f._temp.path().join("leaves_slowly"), "").unwrap();
    let (marker, _acp) = Box::pin(f.execute_open(false, json!({&output: review}))).await;
    assert!(marker.with_file_name("left").is_file(), "the reviewer was stopped on its way out");
    assert!(f.record(&output).await.is_some(), "the review must be accepted");
}

#[tokio::test]
async fn versioned_grant_freezes_the_carried_proposal_and_starts_implementation() {
    let mut f = Fixture::versioned().await;
    let approval = f.enter_gate().await;
    let evidence: domain::run_carry_forward::ApprovalEvidenceV1 = serde_json::from_str(&f.binding().await.evidence_json).unwrap();
    assert_eq!(evidence.proposal_sha256, ContentDigest::of(f.seed.as_bytes()));
    assert!(f.record("approved_proposal").await.is_none());
    f.resolve(&approval).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(f.current_state().await.as_deref(), Some(PREPARE));
    Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
    assert_eq!(f.record("approved_proposal").await.unwrap().content, f.seed);
    let binding = f.binding().await;
    assert!(binding.consumed_transition_id.is_some() && binding.snapshot_artifact_id.is_some());
    let received = f.exchange(json!({"implementation_plan":"Implement the approved proposal.","implementation_backlog":"tasks: []\n","run_state":"{}"})).await;
    assert_eq!(received.iter().find(|block| block["name"] == "approved_proposal").unwrap()["content"], f.seed);
    assert!(f.binding().await.first_execution_started_at.is_some());
    f.write_product("legitimate implementation edit");
    f.restart().await;
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    let writers: Vec<_> = f.queued().await.into_iter().filter(|item| item["agent_id"] == "code_writer").collect();
    assert_eq!(writers.len(), 1);
    assert_eq!(f.run_count("SELECT COUNT(*) FROM artifacts WHERE run_id=$1 AND name='approved_proposal'").await, 1);
}

#[tokio::test]
async fn versioned_rejection_binds_the_next_gate_to_the_refined_proposal() {
    let mut f = Fixture::versioned().await;
    let first = f.enter_gate().await;
    let previous = f.binding().await;
    f.decide(&first, ApprovalResolutionDecision::Rejected).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    assert_eq!(f.current_state().await.as_deref(), Some(REFINE));
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    let mut refined: Value = serde_json::from_str(&f.seed).unwrap();
    refined["title"] = json!("Fresh refinement following rejection");
    let refined = refined.to_string();
    let backlog: Value = serde_json::from_str(&f.record("score_lift_backlog").await.unwrap().content).unwrap();
    let coverage = json!({"proposal_revision_id":"2","source_review_pass_id":backlog["review_pass_id"],"backlog_items_addressed":[],"backlog_items_unresolved":[],"backlog_items_deferred":[],"backlog_items_disputed":[],"sections_changed":[],"factual_claims_added_or_corrected":[],"notes":[]});
    let received = f.exchange(json!({"proposal_current":refined,"proposal_revision_summary":"Refined","proposal_feedback_coverage":coverage})).await;
    assert_eq!(received.iter().find(|block| block["name"] == "proposal_current").unwrap()["content"], f.seed);
    assert_eq!(f.record("proposal_current").await.unwrap().content, refined);
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    let second = f.enter_gate().await;
    let current = f.binding().await;
    assert_eq!((current.generation, &current.approval_id), (previous.generation + 1, &second.id.to_string()));
    let evidence: domain::run_carry_forward::ApprovalEvidenceV1 = serde_json::from_str(&current.evidence_json).unwrap();
    assert_eq!(evidence.proposal_sha256, ContentDigest::of(refined.as_bytes()));
    assert!(f.resolve(&first).await.is_err());
    f.resolve(&second).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    // Another presented version must never be frozen under this grant.
    let presented: i64 = pg_test_support::scalar!(&f.pool, "SELECT generation FROM workflow_approval_versions WHERE approval_id=$1", second.id.to_string());
    let superseded: i64 = pg_test_support::scalar!(&f.pool, "SELECT MIN(generation) FROM workflow_output_versions WHERE run_id=$1 AND name='proposal_current'", f.run.id.to_string());
    let point_at = async |generation: i64| pg_test_support::execute!(&f.pool, "UPDATE workflow_approval_versions SET generation=$2 WHERE approval_id=$1", second.id.to_string(), generation);
    point_at(superseded).await;
    let _ = Box::pin(f.orchestrator.advance_run(f.run.id)).await;
    assert!(superseded < presented && f.queued().await.is_empty() && f.record("approved_proposal").await.is_none());
    point_at(presented).await;
    Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
    assert_eq!(f.record("approved_proposal").await.unwrap().content, refined);
}

#[tokio::test]
async fn versioned_grant_is_void_once_the_reviewed_code_changes() {
    for changed in ["before the decision", "before the transition", "before the dispatch", "before the claim"] {
        let mut f = Fixture::versioned().await;
        let approval = f.enter_gate().await;
        if changed == "before the decision" {
            f.write_product(changed);
            let error = f.resolve(&approval).await.err().expect("a stale grant must be refused");
            assert!(format!("{error:#}").contains("stale_approval_binding"), "{error:#}");
            assert_eq!(f.decision(approval.id).await, ApprovalDecision::Requested);
            continue;
        }
        f.resolve(&approval).await.unwrap();
        if changed == "before the transition" {
            f.write_product(changed);
            let _ = f.orchestrator.advance_run(f.run.id).await;
            assert_eq!(f.current_state().await.as_deref(), Some(GATE));
            continue;
        }
        f.orchestrator.advance_run(f.run.id).await.unwrap();
        if changed == "before the dispatch" {
            f.write_product(changed);
            let _ = Box::pin(f.orchestrator.advance_run(f.run.id)).await;
            assert!(f.queued().await.is_empty() && f.record("approved_proposal").await.is_none());
            continue;
        }
        Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
        f.write_product(changed);
        assert!(!Box::pin(f.execute_queued_preparation()).await.exists());
        assert!(f.binding().await.first_execution_started_at.is_none());
    }
}

/// Every document of an API run already has an immutable accepted version, so
/// its continuation refers to those versions and writes no document to a file.
#[tokio::test]
async fn versioned_source_is_continued_from_its_accepted_records() {
    let mut f = Fixture::activated(Source::new("versioned_api", "versioned_api").await).await;
    assert_eq!(files_under(Path::new(&f.run.artifact_root)), Vec::<PathBuf>::new());
    let (_, received, _) = f.first_review().await;
    assert_eq!(received.iter().find(|block| block["name"] == "proposal_current").unwrap()["content"], f.seed);
    assert_eq!(carried_history(&received), [("audit_report".to_owned(), HISTORY.to_owned())].into());
    f.settle_versioned_review().await;
    let approval = f.enter_open_gate().await;
    f.resolve(&approval).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
    assert_eq!(f.record("approved_proposal").await.unwrap().content, f.seed);
    assert_eq!(f.queued().await.len(), 1);
}

#[tokio::test]
async fn versioned_successor_of_a_file_run_is_continued_with_its_own_findings() {
    Box::pin(continue_with_own_findings("files")).await;
}

#[tokio::test]
async fn versioned_successor_of_an_api_run_is_continued_with_its_own_findings() {
    Box::pin(continue_with_own_findings("versioned_api")).await;
}

const PLAN: &str = "Implement the approved proposal.";
const BACKLOG: &str = "schema_version: implementation_backlog_v1\nproposal_revision_id: '1'\nstatus: ready\nbacklog_items:\n- {id: I1, title: Finish, owner_class: code, description: Finish it, state: open}\n";

/// A continuation that has reached its implementation, and its review output.
async fn implementing(origin: &str) -> (Fixture, String) {
    let mut f = Fixture::activated(Source::new(origin, "versioned_api").await).await;
    let (review, ..) = f.first_review().await;
    f.settle_versioned_review().await;
    let approval = f.enter_open_gate().await;
    f.resolve(&approval).await.unwrap();
    f.orchestrator.advance_run(f.run.id).await.unwrap();
    Box::pin(f.orchestrator.advance_run(f.run.id)).await.unwrap();
    (f, review)
}

fn implementation_plan() -> Value {
    json!({"implementation_plan":PLAN,"implementation_backlog":BACKLOG,"run_state":"{}"})
}

async fn continue_with_own_findings(origin: &str) {
    let (mut f, review) = Box::pin(implementing(origin)).await;
    f.exchange(implementation_plan()).await;
    // The code writer needs the Xcode broker, so its verdict is accepted here.
    let assessment = json!({"implementation_complete":false,"verification_green":false,"remaining_code_tasks":["finish"],"handoff_tasks":[],"known_risks":[],"tests_run":[],"docs_impacted":[]}).to_string();
    accept_records(&f.pool, f.run.id, &[("implementation_self_assessment", "implementation_self_assessment_v2", &assessment)]).await;
    let mut expected = std::collections::BTreeMap::from([
        ("audit_report".to_owned(), HISTORY.to_owned()), ("implementation_plan".into(), PLAN.into()), ("implementation_backlog".into(), BACKLOG.into()),
    ]);
    for name in [review.as_str(), "implementation_self_assessment"] {
        expected.insert(name.into(), f.record(name).await.unwrap_or_else(|| panic!("{name} must be accepted")).content);
    }
    let seed = f.seed.clone();
    let mut next = Fixture::activated(f.blocked().await).await;
    let (_, received, _) = next.first_review().await;
    assert_eq!(received.iter().find(|block| block["name"] == "proposal_current").unwrap()["content"], seed);
    assert_eq!(carried_history(&received), expected);
    next.settle_versioned_review().await;
    next.enter_open_gate().await;
    let evidence: domain::run_carry_forward::ApprovalEvidenceV1 = serde_json::from_str(&next.binding().await.evidence_json).unwrap();
    assert_eq!(evidence.proposal_sha256, ContentDigest::of(seed.as_bytes()));
}

/// An agent that can be reused keeps its process after its turn, and nothing
/// but a reuse or the end of the daemon would close it.
#[tokio::test]
async fn versioned_source_releases_its_idle_agent_when_it_is_continued() {
    let (mut f, _) = Box::pin(implementing("versioned_api")).await;
    let (_, acp) = Box::pin(f.execute_open(false, implementation_plan())).await;
    let mut source = f.blocked().await;
    let idle = acp.idle_provider_sessions().await;
    assert_eq!(idle.len(), 1, "the planning agent stays available");
    let PreviewOutcome::Held { holds } = source.preview().await else { panic!("a process that nobody can release must hold") };
    assert_eq!(holds[0].code, preview_types::HoldCode::SourceBusy);

    source.idle = idle.into_values().collect();
    let config = ServiceConfig { enabled: true, owned_parent: source.owned.clone() };
    let service = CarryForwardService::new(source.pool.clone(), config).with_agents(acp.clone());
    Box::pin(continue_by_commands(&source, &service)).await;
    assert!(acp.idle_provider_sessions().await.is_empty(), "the source no longer needs its agent");
}

#[tokio::test]
async fn versioned_source_is_held_unless_each_document_is_its_own_accepted_version() {
    let source = Source::new("versioned_api", "versioned_api").await;
    let audit = db::repos::artifacts::list_by_run(&source.pool, source.run).await.unwrap().into_iter().find(|a| a.name == "audit_report").unwrap();
    let list_as = async |name: &str, path: &str, sha: &str| pg_test_support::execute!(&source.pool, "UPDATE artifacts SET name=$2,file_path=$3,checksum_sha256=$4 WHERE id=$1", audit.id.to_string(), name, path, sha);
    let (name, path, sha) = (audit.name.as_str(), audit.file_path.as_str(), audit.checksum_sha256.as_deref().unwrap());
    let foreign = path.replace(&source.run.to_string(), &RunId::new().to_string());
    for (case, name, path, sha) in [
        ("other content", name, path, "0".repeat(64).as_str()),
        ("another run", name, &foreign, sha),
        ("another document", "security_report", path, sha),
        ("a version never accepted", name, &path.replace("/1/", "/2/"), sha),
    ] {
        list_as(name, path, sha).await;
        let PreviewOutcome::Held { holds } = source.preview().await else { panic!("{case} must be held") };
        assert_eq!(holds[0].code, preview_types::HoldCode::ArtifactProvenanceInvalid, "{case}");
    }
    list_as(name, path, sha).await;
    source.prepared().await;
}

#[tokio::test]
async fn versioned_source_is_continued_through_the_operator_commands() {
    let source = Source::new("versioned_api", "versioned_api").await;
    let config = ServiceConfig { enabled: true, owned_parent: source.owned.clone() };
    let service = CarryForwardService::new(source.pool.clone(), config);
    let run = Box::pin(continue_by_commands(&source, &service)).await;
    assert_eq!(files_under(Path::new(&run.artifact_root)), Vec::<PathBuf>::new());
}

/// Outside tests a continuation starts only with these commands.
async fn continue_by_commands(source: &Source, service: &CarryForwardService) -> Run {
    use domain::CapabilityToolId::{RunsContinuationActivate, RunsContinuationGet, RunsContinuationPreview, RunsContinueBlocked};
    let mut operator = auth::Principal::new("versioned-source", auth::PrincipalClass::Operator);
    operator.tool_capabilities.extend([RunsContinuationPreview, RunsContinueBlocked, RunsContinuationGet, RunsContinuationActivate]);
    let target = source.prepared().await.plan().summary.target.clone();
    let mut request = json!({
        "run_id":source.run, "profile":"implementation_restart_v1", "limit":50,
        "target":{
            "workflow_yaml_path":"examples/workflows/current.yaml", "agent_catalog_yaml_path":"examples/agents/agents.yaml",
            "expected_workflow_snapshot_hash":target.workflow_snapshot_hash, "expected_catalog_snapshot_hash":target.catalog_snapshot_hash,
            "delivery_configuration_json":source.delivery,
        },
        "selection":{"proposal_input":source.proposal,"reference_inputs":[],"include_dirty_work":true,"excluded_workspace_paths":[]},
    });
    let page = service.call("runs.continuation_preview", &operator, request.clone()).await.unwrap();
    request["expected_plan_sha256"] = page["plan_sha256"].clone();
    request["caller_request_id"] = json!(Uuid::new_v4());
    request["reason"] = json!("Continue the API run");
    let accepted = service.call("runs.continue_blocked", &operator, request).await.unwrap();
    assert_eq!(accepted["status"], "accepted", "{accepted:#}");
    let id = accepted["operation"]["operation_id"].as_str().unwrap();
    let prepared = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let op = continuations::find(&source.pool, id).await.unwrap().unwrap();
            if op.phase != "preparing" { break op; }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }).await.expect("bounded preparation wait");
    assert_eq!(prepared.phase, "prepared", "{prepared:?}");
    let shown = service.call("runs.continuation_get", &operator, json!({"operation_id":id,"cursor":null,"limit":50})).await.unwrap();
    let _: domain::run_carry_forward_api::RunContinuationReadbackV1 = serde_json::from_value(shown).unwrap();
    let manifest = ContentDigest::from_sha256_hex(prepared.manifest_sha256.as_deref().unwrap()).unwrap();
    let activation = service.call("runs.continuation_activate", &operator, json!({
        "operation_id":id, "expected_version":prepared.version, "expected_manifest_sha256":manifest, "caller_request_id":Uuid::new_v4(),
    })).await.unwrap();
    assert_eq!(activation["status"], "accepted", "{activation:#}");
    let successor = continuations::find(&source.pool, id).await.unwrap().unwrap().successor_run_id.unwrap();
    runs::find_by_id(&source.pool, successor.parse().unwrap()).await.unwrap().unwrap()
}

#[tokio::test]
async fn versioned_source_is_not_continued_by_a_file_workflow() {
    let PreviewOutcome::Held { holds } = Source::new("versioned_api", "files").await.preview().await else { panic!("records have no files to install") };
    assert_eq!(holds[0].code, preview_types::HoldCode::TargetPolicyIncompatible);
}

fn files_under(root: &Path) -> Vec<PathBuf> {
    fs::read_dir(root).unwrap().map(|entry| entry.unwrap().path())
        .flat_map(|path| if path.is_dir() { files_under(&path) } else { vec![path] }).collect()
}

/// Names and contents of the labelled history that an agent received.
fn carried_history(received: &[Value]) -> std::collections::BTreeMap<String, String> {
    let mut history = std::collections::BTreeMap::new();
    for block in received.iter().filter(|b| b["name"].as_str().unwrap().starts_with("carry_forward_references/")) {
        let batch: Value = serde_json::from_str(block["content"].as_str().unwrap()).unwrap();
        assert_eq!(batch["authority"], "none");
        for reference in batch["references"].as_array().unwrap() {
            let name = reference["name"].as_str().unwrap().rsplit('/').next().unwrap().to_owned();
            assert!(history.insert(name, reference["content"].as_str().unwrap().to_owned()).is_none());
        }
    }
    history
}

#[path = "../../domain/test-support/records.rs"]
mod test_records;
