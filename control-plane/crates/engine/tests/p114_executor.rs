use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use acp::{AcpRuntimeManager, ExecutionRequest, ExecutionResult};
use anyhow::{Context, Result};
use db::{
    repos::{
        agent_executions,
        workflow_outputs::{self as outputs, drafts, CommitOutputs},
    },
    work_item::WorkItemKind,
};
use domain::{
    agent::AgentStatus,
    ids::{IdeaId, RunId, StageExecutionId},
};
use engine::{
    contracts::DeclaredOutput, event_bus, executor::BackgroundExecutor, orchestrator::Orchestrator,
    recovery::RecoveryService, work_queue::WorkQueue,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::sync::Notify;
use workflow::plan::{CompiledTask, RunPlan};

const REFINE: &str = "state_5_proposal_refined";
const INITIAL: &str = "state_2_proposal_drafted";
const OUTPUTS: [&str; 3] = [
    "proposal_current",
    "proposal_revision_summary",
    "proposal_feedback_coverage",
];

struct WriterAdapter {
    provider: &'static str,
    pool: Mutex<PgPool>,
    calls: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<ExecutionRequest>>>,
    result: Arc<Mutex<BTreeMap<String, String>>>,
    stage_first_result: bool,
    stage_additional_on_call: AtomicUsize,
    pause_before_staging_on_call: AtomicUsize,
    paused_before_staging: Arc<Notify>,
    amend_format_defect: AtomicBool,
    malformed_first_patch_uuid: AtomicBool,
    repair_crash_mode: AtomicUsize,
    file_result_mode: AtomicUsize,
    semantic_target: Mutex<Option<BTreeMap<String, Value>>>,
    staged: Arc<Notify>,
    call_log: Mutex<Option<PathBuf>>,
    crash_marker: Mutex<Option<(PathBuf, Value)>>,
}

impl WriterAdapter {
    fn new(
        pool: PgPool,
        provider: &'static str,
        result: BTreeMap<String, String>,
        stage_first_result: bool,
    ) -> Self {
        Self {
            provider,
            pool: Mutex::new(pool),
            calls: Arc::new(AtomicUsize::new(0)),
            requests: Arc::new(Mutex::new(Vec::new())),
            result: Arc::new(Mutex::new(result)),
            stage_first_result,
            stage_additional_on_call: AtomicUsize::new(usize::MAX),
            pause_before_staging_on_call: AtomicUsize::new(usize::MAX),
            paused_before_staging: Arc::new(Notify::new()),
            amend_format_defect: AtomicBool::new(false),
            malformed_first_patch_uuid: AtomicBool::new(false),
            repair_crash_mode: AtomicUsize::new(0),
            file_result_mode: AtomicUsize::new(0),
            semantic_target: Mutex::new(None),
            staged: Arc::new(Notify::new()),
            call_log: Mutex::new(None),
            crash_marker: Mutex::new(None),
        }
    }
}

#[async_trait::async_trait]
impl acp::adapters::AcpAdapter for WriterAdapter {
    fn provider_name(&self) -> &str {
        self.provider
    }

    fn is_in_process_fixture(&self) -> bool {
        self.provider == "fixture"
    }

    async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
        let pool = self.pool.lock().unwrap().clone();
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(req.clone());
        let values = self.result.lock().unwrap().clone();
        let execution = req
            .agent_execution_id
            .context("normal executor must persist its execution")?;
        if let Some(path) = self.call_log.lock().unwrap().clone() {
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            writeln!(
                log,
                "{}",
                json!({"agent_execution_id":execution,"agent_id":req.agent_id,"provider":req.provider})
            )?;
            log.sync_all()?;
        }
        if self.pause_before_staging_on_call.load(Ordering::SeqCst) == call {
            self.paused_before_staging.notify_one();
            std::future::pending::<()>().await;
        }
        let semantic = self.semantic_target.lock().unwrap().clone();
        if let Some(target) = semantic.filter(|_| call > 0) {
            let template = req
                .prompt
                .split_once("AMENDMENT_RESPONSE_TEMPLATE\n")
                .context("semantic repair template missing")?
                .1;
            let mut response = serde_json::Deserializer::from_str(template)
                .into_iter::<Value>()
                .next()
                .context("empty semantic template")??;
            let paths = req
                .prompt
                .split_once("Allowed exact per-output paths: ")
                .context("semantic path authority missing")?
                .1;
            let paths = serde_json::Deserializer::from_str(paths)
                .into_iter::<BTreeMap<String, Vec<String>>>()
                .next()
                .context("empty semantic path authority")??;
            let mut operations = Vec::new();
            for (output, allowed) in paths {
                let old: Value = serde_json::from_str(&values[&output])?;
                for path in allowed {
                    if let Some(value) = target[&output].pointer(&path) {
                        operations.push(json!({"kind":"json","output_name":output,"op":"replace","path":path,"value":value}));
                    } else if old.pointer(&path).is_some() {
                        operations.push(
                            json!({"kind":"json","output_name":output,"op":"remove","path":path}),
                        );
                    }
                }
            }
            response["CHAINWORKS_OUTPUT"]["proposal_draft_amendment"]["operations"] =
                operations.into();
            let mut result = ExecutionResult::from_durable_submission(execution);
            result.discovered_artifacts.push(acp::DiscoveredArtifact {
                name: "proposal_draft_amendment".to_owned(),
                content: serde_json::to_vec(
                    &response["CHAINWORKS_OUTPUT"]["proposal_draft_amendment"],
                )?,
                source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            });
            return Ok(result);
        }
        if self.amend_format_defect.load(Ordering::SeqCst) && call > 0 {
            let template = req
                .prompt
                .split_once("AMENDMENT_RESPONSE_TEMPLATE\n")
                .context("repair turn must contain its owned amendment template")?
                .1;
            let mut response = serde_json::Deserializer::from_str(template)
                .into_iter::<Value>()
                .next()
                .context("missing amendment response template")??;
            let amendment = &mut response["CHAINWORKS_OUTPUT"]["proposal_draft_amendment"];
            let operation = &mut amendment["operations"][0];
            operation["value"] = match operation["path"].as_str() {
                Some("/notes") => {
                    assert_eq!(operation["op"], "add");
                    "One bounded field correction.".into()
                }
                Some("/backlog_items_addressed") => {
                    assert_eq!(operation["op"], "replace");
                    (1..=9).map(|id| json!(format!("I{id}"))).collect()
                }
                path => panic!("unexpected format repair path {path:?}"),
            };
            if self.malformed_first_patch_uuid.load(Ordering::SeqCst) {
                if call == 1 {
                    let mut malformed = amendment["basis"]["run_id"]
                        .as_str()
                        .context("amendment template omitted run UUID")?
                        .to_owned();
                    malformed.pop();
                    amendment["basis"]["run_id"] = malformed.into();
                } else if call == 2 {
                    let private_revisions: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM workflow_proposal_draft_revisions WHERE run_id=$1",
                    )
                    .bind(req.run_id.to_string())
                    .fetch_one(&pool)
                    .await?;
                    let receipts: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM workflow_proposal_draft_receipts WHERE run_id=$1",
                    )
                    .bind(req.run_id.to_string())
                    .fetch_one(&pool)
                    .await?;
                    assert_eq!(
                        private_revisions, 1,
                        "rejected UUID must leave only the root"
                    );
                    assert_eq!(receipts, 0, "rejected UUID must not obtain a patch receipt");
                }
            }
            let mut result = ExecutionResult::from_durable_submission(execution);
            result.discovered_artifacts.push(acp::DiscoveredArtifact {
                name: "proposal_draft_amendment".into(),
                content: serde_json::to_vec(amendment)?,
                source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            });
            let crash = self.repair_crash_mode.load(Ordering::SeqCst);
            if crash > 0 {
                let request: drafts::AmendDraft = serde_json::from_value(amendment.clone())?;
                if crash >= 2 {
                    // Seed the exact daemon-owned response-receipt crash window.
                    drafts::finish_provider_send(
                        &pool,
                        &request.grant_id,
                        &json!({
                            "status":"completed","elapsed_ms":1,"usage":null,"cost_cents":null,
                            "returned_outputs":result.discovered_artifacts
                        }),
                    )
                    .await?;
                }
                if crash >= 3 {
                    // This is a provider response with an existing send fence,
                    // not a fresh operator amendment. Reconcile its persisted
                    // envelope through the engine-owned response path.
                    assert!(drafts::reconcile_provider_sends(&pool, &request.basis,
                        &request.current_stage_execution_id, &request.current_agent_execution_id).await?);
                }
                self.staged.notify_one();
                std::future::pending::<()>().await;
            }
            return Ok(result);
        }
        if !req.worktree_write_enabled && !req.expected_output_paths.is_empty() {
            let mut result = ExecutionResult::from_durable_submission(execution);
            let context = domain::discovery::PrePromptExpectedOutputContext {
                agent_execution_id: execution.to_string(),
                stage_execution_id: req.stage_execution_id.clone().context("missing stage")?,
                attempt_number: req.attempt_number,
                session_generation_id: req.session_generation_id.clone().unwrap_or_default(),
                prompt_turn_id: "fixture-primary".into(), discovery_generation_id: uuid::Uuid::new_v4().to_string(),
            };
            result.pre_prompt_expected_outputs = req.expected_outputs.iter().map(|spec|
                domain::discovery::StdDiscoveryFilesystem::capture_pre_prompt_expected_output_metadata(spec, &context)
            ).collect();
            for spec in &req.expected_outputs {
                let bytes = values.get(&spec.output_name).context("file fixture output missing")?;
                if self.file_result_mode.load(Ordering::SeqCst) == 1
                    && spec.output_name == "proposal_revision_summary" { continue; }
                if self.file_result_mode.load(Ordering::SeqCst) == 3
                    && spec.output_name == "proposal_revision_summary" {
                    std::fs::write(&spec.target_path, &bytes.as_bytes()[..bytes.len()/2])?;
                    std::fs::File::open(&spec.target_path)?.sync_all()?;
                    let (path, mut marker) = self.crash_marker.lock().unwrap().clone()
                        .context("missing owned private-file cutpoint")?;
                    marker["point"] = "during_second_file".into();
                    marker["source_agent_execution_id"] = execution.to_string().into();
                    marker["private_paths"] = serde_json::to_value(&req.expected_output_paths)?;
                    crate::parity_control::write_atomic_json(&path, &marker)?;
                    std::fs::File::open(path.parent().unwrap())?.sync_all()?;
                    std::future::pending::<()>().await;
                }
                std::fs::write(&spec.target_path, bytes)?;
                std::fs::OpenOptions::new().read(true).open(&spec.target_path)?.sync_all()?;
                let mut receipt = json!({"mode":"direct_file_ref",
                    "output_name":spec.output_name,"path":spec.target_path,
                    "sha256":db::evidence_spool::sha256_hex(bytes.as_bytes()),"size_bytes":bytes.len()});
                match self.file_result_mode.load(Ordering::SeqCst) {
                    2 => receipt["sha256"] = "0".repeat(64).into(),
                    4 => { receipt.as_object_mut().unwrap().remove("sha256"); },
                    5 => receipt["sha256"] = "not-a-sha256".into(),
                    6 => { receipt["sha256"] = "<sha256>".into(); receipt["size_bytes"] = 0.into(); },
                    7 => { receipt.as_object_mut().unwrap().remove("size_bytes"); },
                    8 => receipt["size_bytes"] = 0.into(),
                    _ => {},
                }
                result.discovered_artifacts.push(acp::DiscoveredArtifact {
                    name: spec.output_name.clone(), source_path: None,
                    source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
                    content: serde_json::to_vec(&receipt)?,
                });
            }
            return Ok(result);
        }
        if (self.stage_first_result && call == 0)
            || self.stage_additional_on_call.load(Ordering::SeqCst) == call
        {
            let stage = req
                .stage_execution_id
                .as_deref()
                .context("missing stage execution")?;
            let records = req
                .input_manifest
                .as_ref()
                .and_then(|manifest| manifest.workflow_records())
                .context("missing pinned records")?;
            let generation: i64 = sqlx::query_scalar("SELECT forge.field(payload_json,'$.workflow_output_generation')::bigint FROM work_items WHERE run_id=$1 AND forge.field(payload_json,'$.workflow_output_execution')=$2")
                .bind(req.run_id.to_string()).bind(execution.to_string()).fetch_one(&pool).await?;
            let inputs: Vec<_> = records
                .iter()
                .filter(|input| !input.name.starts_with("retained_draft/"))
                .map(|input| input.name.clone())
                .collect();
            outputs::submit(
                &pool,
                &CommitOutputs {
                    run_id: req.run_id,
                    stage_execution_id: stage,
                    agent_execution_id: Some(&execution.to_string()),
                    expected_generation: generation,
                    idempotency_key: &format!("fixture-staged:{execution}"),
                    inputs: &inputs,
                    outputs: &values,
                },
            )
            .await?;
            let backlog: Value = serde_json::from_str(
                &records
                    .iter()
                    .find(|input| input.name == "score_lift_backlog")
                    .context("missing backlog")?
                    .content,
            )?;
            if !req.worktree_write_enabled {
                drafts::import_submission(
                    &pool,
                    &drafts::DraftBasis {
                        run_id: req.run_id,
                        source_stage_execution_id: stage.to_owned(),
                        source_agent_execution_id: execution.to_string(),
                        task_name: "refine_proposal".to_owned(),
                        review_pass_id: backlog["review_pass_id"].as_str().unwrap().to_owned(),
                        input_generation: generation,
                        input_hashes: records
                            .iter()
                            .map(|input| (input.name.clone(), input.sha256.clone()))
                            .collect(),
                    },
                )
                .await?;
            }
            if let Some((path, mut marker)) = self.crash_marker.lock().unwrap().clone() {
                marker["source_agent_execution_id"] = execution.to_string().into();
                crate::parity_control::write_atomic_json(&path, &marker)?;
                std::fs::File::open(path.parent().unwrap())?.sync_all()?;
            }
            self.staged.notify_one();
            // Model a process dying after durable staging, before returning its ACP result.
            std::future::pending::<()>().await;
        }
        let mut result = ExecutionResult::from_durable_submission(execution);
        result.discovered_artifacts = values
            .into_iter()
            .map(|(name, content)| acp::DiscoveredArtifact {
                name,
                content: content.into_bytes(),
                source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            })
            .collect();
        Ok(result)
    }
}

struct Harness {
    _directory: Option<tempfile::TempDir>,
    database_url: String,
    pool: PgPool,
    run: RunId,
    stage: StageExecutionId,
    invoke_id: String,
    state: &'static str,
    task: CompiledTask,
    queue: WorkQueue,
    executor: Arc<BackgroundExecutor>,
    adapter: Arc<WriterAdapter>,
}

async fn pool(url: &str) -> Result<PgPool> {
    crate::pg_fixture::registered(url).await
}

fn stock_catalog() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples/agents/agents.yaml")
}

fn compile_stock_opt_in(root: &Path, targeted: bool) -> Result<RunPlan> {
    let source = stock_catalog()
        .parent()
        .unwrap()
        .join("../workflows/full-mvp-live.yaml");
    let mut definition: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(source)?)?;
    if targeted {
        definition["workflow"]["execution"]["proposal_repair"] = "targeted_v1".into();
    } else {
        definition["workflow"]["execution"]
            .as_mapping_mut()
            .unwrap()
            .remove(serde_yaml::Value::String("proposal_repair".to_owned()));
    }
    // P113 has its own integration suite; this fixture keeps the real P114 task
    // and catalog contracts without requiring a separately published review graph.
    definition["workflow"]
        .as_mapping_mut()
        .unwrap()
        .remove(serde_yaml::Value::String(
            "review_context_contract_version".to_owned(),
        ));
    let path = root.join("workflow.yaml");
    std::fs::write(&path, serde_yaml::to_string(&definition)?)?;
    let authored =
        workflow::compiler::compile(path.to_str().unwrap(), stock_catalog().to_str().unwrap())?;
    // Isolate retained-output recovery from P058's independent active-provider
    // reconciliation gate. All real writer bindings, permissions and schemas
    // remain in the snapshot; a separate case proves that enabled P058 holds.
    let mut catalog: Value = serde_json::from_str(&authored.catalog_snapshot_json)?;
    for policy in catalog["escalation_policies"]
        .as_array_mut()
        .context("stock escalation policies missing")?
    {
        policy["enabled_default"] = false.into();
    }
    workflow::compiler::compile_from_snapshot_json(
        &authored.workflow_snapshot_json,
        &catalog.to_string(),
        stock_catalog().to_str().unwrap(),
    )
}

fn proposal(pass: &str, label: &str) -> String {
    json!({
        "schema_version":"proposal_document_v1",
        "proposal_id":"p114-executor-documentation-example",
        "proposal_revision_id":format!("documentation-{pass}"),
        "summary":label,
        "scope":"Wording changes in a synthetic documentation example.",
        "rollout_contract_v1":{
            "schema_version":"rollout_contract_v1",
            "applicability":"not_applicable",
            "not_applicable_justification":"This synthetic proposal changes documentation wording only; it changes no executable behavior, stored data, permissions, or deployment."
        }
    }).to_string()
}

fn reply(pass: &str, count: usize, label: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (OUTPUTS[0].to_owned(), proposal(pass,label)),
        (OUTPUTS[1].to_owned(), format!("# Revision summary\n{label}\n")),
        (OUTPUTS[2].to_owned(), json!({
            "proposal_revision_id":format!("revision-{pass}"), "source_review_pass_id":pass,
            "backlog_items_addressed": (1..=count).map(|id| format!("I{id}")).collect::<Vec<_>>(),
            "backlog_items_unresolved":[], "backlog_items_deferred":[], "backlog_items_disputed":[],
            "sections_changed":[], "factual_claims_added_or_corrected":[], "notes":"Current-pass changes."
        }).to_string()),
    ])
}

fn semantic_fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/p114-semantic-checks.json")).unwrap()
}

fn semantic_bundle(fixture: &Value, lane: &str) -> BTreeMap<String, Value> {
    let pass = fixture["backlog"]["review_pass_id"].as_str().unwrap();
    let mut doc: Value = serde_json::from_str(&proposal(
        pass,
        "Synthetic proposal-statement check fixture.",
    ))
    .unwrap();
    for (name, value) in fixture[lane][OUTPUTS[0]].as_object().unwrap() {
        doc[name] = value.clone();
    }
    let vocabulary = doc["rollout_contract_v1"]["decision_vocabulary"].clone();
    let obsolete = doc["rollout_contract_v1"].get("status_vocabulary").cloned();
    doc["rollout_contract_v1"] = json!({
        "schema_version":"rollout_contract_v1","applicability":"not_applicable",
        "not_applicable_justification":"This synthetic fixture evaluates proposed documentation statements and separately consumed receipts. It deploys no feature and claims no runtime verification.",
        "decision_vocabulary":vocabulary,
    });
    if let Some(value) = obsolete {
        doc["rollout_contract_v1"]["status_vocabulary"] = value;
    }
    let mut coverage = fixture[lane][OUTPUTS[2]].clone();
    let items = fixture["backlog"]["items"].as_array().unwrap();
    coverage["backlog_items_addressed"] = items
        .iter()
        .filter(|item| item["owner_class"] == "proposal_writer")
        .map(|item| item["id"].clone())
        .collect::<Vec<_>>()
        .into();
    coverage["backlog_items_deferred"] = items
        .iter()
        .filter(|item| item["owner_class"] != "proposal_writer")
        .map(|item| item["id"].clone())
        .collect::<Vec<_>>()
        .into();
    coverage["backlog_items_unresolved"] = json!([]);
    coverage["backlog_items_disputed"] = json!([]);
    coverage["sections_changed"] = json!([]);
    coverage["notes"] =
        "Synthetic check of proposal statements; runtime verification remains deferred.".into();
    BTreeMap::from([
        (OUTPUTS[0].to_owned(), doc),
        (OUTPUTS[1].to_owned(), fixture[lane][OUTPUTS[1]].clone()),
        (OUTPUTS[2].to_owned(), coverage),
    ])
}

fn encode_bundle(bundle: &BTreeMap<String, Value>) -> BTreeMap<String, String> {
    bundle
        .iter()
        .map(|(name, value)| (name.clone(), value.to_string()))
        .collect()
}

impl Harness {
    async fn new(
        state: &'static str,
        provider: &'static str,
        count: usize,
        stage_first_result: bool,
        attempt: i64,
    ) -> Result<Self> {
        Self::new_with_mode(state, provider, count, stage_first_result, attempt, true).await
    }

    async fn new_with_mode(
        state: &'static str,
        provider: &'static str,
        count: usize,
        stage_first_result: bool,
        attempt: i64,
        targeted: bool,
    ) -> Result<Self> {
        Self::new_with_directory(
            tempfile::tempdir()?,
            state,
            provider,
            count,
            stage_first_result,
            attempt,
            targeted,
        )
        .await
    }

    async fn new_with_directory(
        directory: tempfile::TempDir,
        state: &'static str,
        provider: &'static str,
        count: usize,
        stage_first_result: bool,
        attempt: i64,
        targeted: bool,
    ) -> Result<Self> {
        let root = directory.path().canonicalize()?;
        let database_url = format!("{}", root.join("control-plane.db").display());
        let pool = pool(&database_url).await?;
        let plan = compile_stock_opt_in(&root, targeted)?;
        assert_eq!(
            plan.variables
                .get("p114_targeted_repair")
                .and_then(Value::as_bool),
            targeted.then_some(true)
        );
        let task = plan.states[state].tasks[0].clone();
        assert_eq!(task.agent.agent_id, "proposal_writer");
        let run = RunId::new();
        let stage = StageExecutionId::new();
        let idea = IdeaId::new();
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES ($1,'P114 normal writer','Refine current-pass changes',$2)")
            .bind(idea.to_string()).bind(&now).execute(&pool).await?;
        sqlx::query("INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,workspace_root,artifact_root,started_at,current_state,workflow_yaml_path,agent_catalog_yaml_path,workflow_snapshot_json,catalog_snapshot_json,workflow_snapshot_hash,catalog_snapshot_hash,chainworks_meta_root) VALUES ($1,$2,'running','full_mvp_live','Full MVP Live',$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
            .bind(run.to_string()).bind(idea.to_string()).bind(root.to_str().unwrap()).bind(root.to_str().unwrap()).bind(&now).bind(state)
            .bind(root.join("workflow.yaml").to_str().unwrap()).bind(stock_catalog().to_str().unwrap())
            .bind(&plan.workflow_snapshot_json).bind(&plan.catalog_snapshot_json).bind(&plan.workflow_snapshot_hash).bind(&plan.catalog_snapshot_hash)
            .bind(root.join(".chainworks").to_str().unwrap()).execute(&pool).await?;
        if targeted {
            // Fixture release is local to this synthetic DB. Production uses
            // evidence-checked StartRun admission; no global policy is enabled.
            sqlx::query("INSERT INTO p114_run_admissions(run_id,enable_revision,mode,status,reasons_json,workflow_sha256,catalog_sha256) SELECT id,0,'targeted_v1','pass','[]',workflow_snapshot_hash,catalog_snapshot_hash FROM runs WHERE id=$1")
                .bind(run.to_string()).execute(&pool).await?;
        }
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,attempt_number,iteration) VALUES ($1,$2,$3,'Actual proposal writer','running',$4,$5,1)")
            .bind(stage.to_string()).bind(run.to_string()).bind(state).bind(now).bind(attempt).execute(&pool).await?;
        let mut result = reply("pass-A", count, "Current review changes.");
        if state == INITIAL {
            result.remove(OUTPUTS[2]);
        }
        let adapter = Arc::new(WriterAdapter::new(
            pool.clone(),
            provider,
            result,
            stage_first_result,
        ));
        let (queue, executor) = Self::runtime(pool.clone(), adapter.clone());
        let h = Self {
            _directory: Some(directory),
            database_url,
            pool,
            run,
            stage,
            invoke_id: format!("p114-invoke:{stage}"),
            state,
            task,
            queue,
            executor,
            adapter,
        };
        h.commit_inputs("pass-A").await?;
        h.enqueue().await?;
        Ok(h)
    }

    fn runtime(
        pool: PgPool,
        adapter: Arc<WriterAdapter>,
    ) -> (WorkQueue, Arc<BackgroundExecutor>) {
        let events = event_bus::new_bus(64);
        let queue = WorkQueue::new(pool.clone());
        let orchestrator = Arc::new(Orchestrator::new(
            pool.clone(),
            events.clone(),
            queue.clone(),
        ));
        let acp = Arc::new(AcpRuntimeManager::new_with_adapters(vec![adapter]));
        let executor = Arc::new(BackgroundExecutor::new(
            pool,
            queue.clone(),
            orchestrator,
            acp,
            events,
        ));
        (queue, executor)
    }

    async fn commit_inputs(&self, pass: &str) -> Result<i64> {
        self.commit_inputs_with_backlog(pass, None).await
    }

    async fn commit_inputs_with_backlog(&self, pass: &str, backlog: Option<&Value>) -> Result<i64> {
        let values = self.task.inputs.iter().map(|name| {
            let body = match name.as_str() {
                "score_lift_backlog" => backlog.cloned().unwrap_or_else(||json!({"review_pass_id":pass,"source_proposal_artifact":"proposal_current","items":(1..=9).map(|id|json!({"id":format!("I{id}"),"summary":format!("Review case {id}")})).collect::<Vec<_>>()})).to_string(),
                "proposal_current" => proposal(pass,&format!("Previously accepted documentation for {pass}.")),
                "idea_brief" => "# Frozen idea\nRefine current-pass changes.".to_owned(),
                _ => json!({"review_pass_id":pass}).to_string(),
            };
            (name.clone(), body)
        }).collect();
        outputs::commit(
            &self.pool,
            &CommitOutputs {
                run_id: self.run,
                stage_execution_id: &self.stage.to_string(),
                agent_execution_id: None,
                expected_generation: outputs::current_generation(&self.pool, self.run).await?,
                idempotency_key: &format!("inputs-{pass}"),
                inputs: &[],
                outputs: &values,
            },
        )
        .await
    }

    async fn enqueue(&self) -> Result<()> {
        let task = &self.task;
        let declared: Vec<_> = task
            .outputs
            .iter()
            .map(|name| DeclaredOutput {
                output_name: name.clone(),
                target_path: name.clone(),
                schema: task.output_schemas.get(name).cloned(),
                reuse_policy: None,
                companion_output_name: None,
                companion_path: None,
            })
            .collect();
        self.queue.enqueue_with_id(self.invoke_id.clone(), WorkItemKind::InvokeAgent, Some(self.run), Some(self.state.into()), json!({
            "run_id":self.run,"stage_id":self.state,"stage_execution_id":self.stage,
            "agent_id":task.agent.agent_id,"provider":self.adapter.provider,"model":task.agent.model,
            "backend_profile_id":task.agent.backend_profile_id,"permission_profile":task.agent.permission_profile,
            "task_name":task.task_name,"task_inputs":task.inputs,"task_outputs":task.outputs,
            "declared_outputs":declared,"worktree_write_enabled":task.agent.worktree_write_enabled,
            "worktree_strategy":task.agent.worktree_strategy,"session_reuse_scope":null,
            "prompt":"Use this real frozen proposal-writer task and current accepted inputs.",
            "task_index":0,"total_tasks":1
        })).await?;
        self.due().await
    }

    async fn due(&self) -> Result<()> {
        sqlx::query("UPDATE work_items SET scheduled_at=$1 WHERE run_id=$2 AND status='pending'")
            .bind((chrono::Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
            .bind(self.run.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn interrupt_after_staging(&self) -> Result<()> {
        let executor = self.executor.clone();
        let mut invocation = tokio::spawn(async move { Box::pin(executor.process_next_item()).await });
        let staged = tokio::select! {
            result = &mut invocation => anyhow::bail!("fixture execution stopped before staging: {result:?}"),
            staged = tokio::time::timeout(Duration::from_secs(30), self.adapter.staged.notified()) => staged,
        };
        invocation.abort();
        let stopped = invocation.await;
        staged.context("fixture did not durably stage its first actual writer result")?;
        assert!(stopped.is_err_and(|error| error.is_cancelled()));
        Ok(())
    }

    async fn restart(&mut self) -> Result<()> {
        // The execution store has a single PostgreSQL owner. Drop the
        // old lease before reopening and read all assertions via its successor.
        self.pool.close().await;
        self.pool = pool(&self.database_url).await?;
        *self.adapter.pool.lock().unwrap() = self.pool.clone();
        (self.queue, self.executor) = Self::runtime(self.pool.clone(), self.adapter.clone());
        let recovery = RecoveryService::new(
            self.pool.clone(), self.queue.clone(), event_bus::new_bus(64),
        );
        Box::pin(recovery.run_startup_repair_and_drain()).await?;
        Ok(())
    }

    async fn recover_and_invoke(&mut self) -> Result<()> {
        self.restart().await?;
        let executor = self.executor.clone();
        self.due().await?;
        for _ in 0..16 {
            self.due().await?;
            let result = Box::pin(executor.process_next_item()).await;
            let status: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
                .bind(&self.invoke_id)
                .fetch_one(&self.pool)
                .await?;
            if matches!(status.as_str(), "completed" | "failed") {
                result?;
                anyhow::ensure!(
                    status == "completed",
                    "recovered invocation terminated as {status}"
                );
                return Ok(());
            }
            if !result? {
                let state:Vec<String>=sqlx::query_scalar("SELECT json_build_object('run_status',r.status,'stage_status',s.status,'invoke_status',w.status,'scheduled_at',w.scheduled_at,'attempt_count',w.attempt_count,'last_error',w.last_error,'claimed_execution',forge.field(w.payload_json,'$.p058_claimed.agent_execution_id'))::text FROM work_items w JOIN runs r ON r.id=w.run_id JOIN stage_executions s ON s.id=forge.field(w.payload_json,'$.stage_execution_id') WHERE w.id=$1")
                    .bind(&self.invoke_id).fetch_all(&self.pool).await?;
                anyhow::bail!("restart queue emptied before recovering its invocation: {state:?}");
            }
        }
        anyhow::bail!("restart did not reach the recovered invocation within 16 queue items")
    }

    async fn recover_and_interrupt_at(&mut self, signal: Arc<Notify>) -> Result<()> {
        self.restart().await?;
        let executor = self.executor.clone();
        let pool = self.pool.clone();
        let run = self.run;
        let mut invocation: tokio::task::JoinHandle<Result<()>> = tokio::spawn(async move {
            for _ in 0..16 {
                sqlx::query(
                    "UPDATE work_items SET scheduled_at=$1 WHERE run_id=$2 AND status='pending'",
                )
                .bind((chrono::Utc::now() - chrono::Duration::seconds(2)).to_rfc3339())
                .bind(run.to_string())
                .execute(&pool)
                .await?;
                anyhow::ensure!(
                    Box::pin(executor.process_next_item()).await?,
                    "recovery queue emptied before its controlled checkpoint"
                );
            }
            anyhow::bail!("recovery did not reach its controlled checkpoint within 16 queue items")
        });
        tokio::select! {
            _=signal.notified()=> {
                invocation.abort();
                assert!(invocation.await.is_err_and(|error|error.is_cancelled()));
                Ok(())
            },
            finished=&mut invocation=>anyhow::bail!("recovery ended before its controlled checkpoint: {finished:?}"),
            _=tokio::time::sleep(Duration::from_secs(30))=> {
                invocation.abort();
                let _=invocation.await;
                anyhow::bail!("recovery did not reach its controlled checkpoint before timeout")
            },
        }
    }

    async fn accepted_reply(
        &self,
        values: &BTreeMap<String, String>,
        generation: i64,
    ) -> Result<()> {
        assert_eq!(
            outputs::current_generation(&self.pool, self.run).await?,
            generation
        );
        for (name, body) in values {
            let record = outputs::read_at(&self.pool, self.run, name, generation)
                .await?
                .context("missing accepted writer output")?;
            assert_eq!(record.generation, generation);
            assert_eq!(record.content, *body);
            assert_eq!(
                record.sha256,
                db::evidence_spool::sha256_hex(body.as_bytes())
            );
        }
        Ok(())
    }

    fn expected(&self) -> BTreeMap<String, String> {
        self.adapter.result.lock().unwrap().clone()
    }

    fn configure_notes_repair(&self, crash_mode: usize) -> Result<BTreeMap<String, String>> {
        self.adapter
            .amend_format_defect
            .store(true, Ordering::SeqCst);
        self.adapter
            .repair_crash_mode
            .store(crash_mode, Ordering::SeqCst);
        let mut expected = self.expected();
        let mut coverage: Value = serde_json::from_str(&expected[OUTPUTS[2]])?;
        coverage["notes"] = "One bounded field correction.".into();
        expected.insert(OUTPUTS[2].to_owned(), coverage.to_string());
        let mut root = self.adapter.result.lock().unwrap();
        let mut coverage: Value = serde_json::from_str(&root[OUTPUTS[2]])?;
        coverage.as_object_mut().unwrap().remove("notes");
        root.insert(OUTPUTS[2].to_owned(), coverage.to_string());
        Ok(expected)
    }

    async fn enable_writer_escalation(&self) -> Result<()> {
        let run = db::repos::runs::find_by_id(&self.pool, self.run)
            .await?
            .unwrap();
        let mut catalog: Value =
            serde_json::from_str(run.catalog_snapshot_json.as_deref().unwrap())?;
        let policy = catalog["escalation_policies"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|policy| policy["policy_id"] == "proposal_writer_quota_escalation")
            .context("stock writer escalation policy missing")?;
        policy["enabled_default"] = true.into();
        let plan = workflow::compiler::compile_from_snapshot_json(
            run.workflow_snapshot_json.as_deref().unwrap(),
            &catalog.to_string(),
            stock_catalog().to_str().unwrap(),
        )?;
        sqlx::query("UPDATE runs SET catalog_snapshot_json=$1,catalog_snapshot_hash=$2 WHERE id=$3")
            .bind(plan.catalog_snapshot_json)
            .bind(plan.catalog_snapshot_hash)
            .bind(self.run.to_string())
            .execute(&self.pool)
            .await?;
        sqlx::query("UPDATE p114_run_admissions SET catalog_sha256=(SELECT catalog_snapshot_hash FROM runs WHERE id=$1) WHERE run_id=$2")
            .bind(self.run.to_string()).bind(self.run.to_string()).execute(&self.pool).await?;
        Ok(())
    }

    async fn enable_file_control(&self) -> Result<()> {
        let run = db::repos::runs::find_by_id(&self.pool, self.run).await?.unwrap();
        // StartRun normally provisions this operator-owned runtime directory.
        std::fs::create_dir_all(run.chainworks_meta_root.as_deref().context("missing meta root")?)?;
        let mut workflow: Value = serde_json::from_str(run.workflow_snapshot_json.as_deref().unwrap())?;
        workflow["workflow"]["execution"]["proposal_file_control"] = "atomic_v1".into();
        let plan = workflow::compiler::compile_from_snapshot_json(&workflow.to_string(),
            run.catalog_snapshot_json.as_deref().unwrap(), stock_catalog().to_str().unwrap())?;
        sqlx::query("UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2 WHERE id=$3")
            .bind(plan.workflow_snapshot_json).bind(plan.workflow_snapshot_hash).bind(self.run.to_string()).execute(&self.pool).await?;
        sqlx::query("UPDATE p114_run_admissions SET workflow_sha256=(SELECT workflow_snapshot_hash FROM runs WHERE id=$1) WHERE run_id=$2")
            .bind(self.run.to_string()).bind(self.run.to_string()).execute(&self.pool).await?;
        Ok(())
    }

    async fn freeze_ollama_binding(&mut self) -> Result<()> {
        let run = db::repos::runs::find_by_id(&self.pool, self.run).await?.unwrap();
        let mut catalog: Value = serde_json::from_str(run.catalog_snapshot_json.as_deref().unwrap())?;
        catalog["backend_profiles"]["p114_local_text"] = json!({"provider":"ollama_text",
            "model":acp::adapters::ollama_text::PINNED_MODEL});
        let mut workflow: Value = serde_json::from_str(run.workflow_snapshot_json.as_deref().unwrap())?;
        workflow["workflow"]["execution"]["proposal_repair_backend_profile"] = "p114_local_text".into();
        let plan = workflow::compiler::compile_from_snapshot_json(
            &workflow.to_string(), &catalog.to_string(), stock_catalog().to_str().unwrap(),
        )?;
        self.task = plan.states[self.state].tasks[0].clone();
        assert_eq!(self.task.agent.provider, "ollama_text");
        sqlx::query("UPDATE runs SET workflow_snapshot_json=$1,workflow_snapshot_hash=$2,catalog_snapshot_json=$3,catalog_snapshot_hash=$4 WHERE id=$5")
            .bind(plan.workflow_snapshot_json).bind(plan.workflow_snapshot_hash)
            .bind(plan.catalog_snapshot_json).bind(plan.catalog_snapshot_hash).bind(self.run.to_string())
            .execute(&self.pool).await?;
        sqlx::query("UPDATE p114_run_admissions SET workflow_sha256=(SELECT workflow_snapshot_hash FROM runs WHERE id=$1),catalog_sha256=(SELECT catalog_snapshot_hash FROM runs WHERE id=$2) WHERE run_id=$3")
            .bind(self.run.to_string()).bind(self.run.to_string()).bind(self.run.to_string()).execute(&self.pool).await?;
        let object: BTreeMap<String, Value> = self.expected().into_iter()
            .map(|(name, body)| (name, Value::String(body))).collect();
        let prompt = format!("This is a deterministic provider integration case using the current frozen refinement task. Return exactly this JSON object, preserving every field and text value. Do not execute tools, change the contents, or add commentary. {}",
            json!({"CHAINWORKS_OUTPUT":object}));
        sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('provider','ollama_text','backend_profile_id','p114_local_text','model',$1::text,'effort',NULL,'prompt',$2))::text WHERE id=$3 AND status='pending'")
            .bind(acp::adapters::ollama_text::PINNED_MODEL).bind(prompt).bind(&self.invoke_id).execute(&self.pool).await?;
        let events = event_bus::new_bus(64);
        let queue = WorkQueue::new(self.pool.clone());
        let orchestrator = Arc::new(Orchestrator::new(self.pool.clone(), events.clone(), queue.clone()));
        self.executor = Arc::new(BackgroundExecutor::new(self.pool.clone(), queue.clone(), orchestrator,
            Arc::new(AcpRuntimeManager::new()), events));
        self.queue = queue;
        Ok(())
    }

    async fn invoke(&self) -> Result<bool> {
        match Box::pin(self.executor.process_next_item()).await {
            Ok(value) => Ok(value),
            Err(error) => {
                let facts:Vec<String>=sqlx::query_scalar("SELECT json_build_object('execution_status',a.status,'owner_id',a.owner_id,'output_settlement',f.output_settlement,'valid_required_outputs',f.valid_required_outputs,'claim_state',c.claim_state,'claim_owner',c.owner_id)::text FROM agent_executions a LEFT JOIN agent_execution_runtime_facts f ON f.agent_execution_id=a.id LEFT JOIN artifact_source_generation_claims c ON c.agent_execution_id=a.id WHERE a.stage_execution_id=$1")
                    .bind(self.stage.to_string()).fetch_all(&self.pool).await?;
                let grants: Vec<String> = sqlx::query_scalar(
                    "SELECT grant_json FROM workflow_proposal_draft_grants WHERE run_id=$1",
                )
                .bind(self.run.to_string())
                .fetch_all(&self.pool)
                .await?;
                Err(error.context(format!(
                    "fixture execution facts={facts:?}; grants={grants:?}"
                )))
            }
        }
    }
}

#[tokio::test]
async fn actual_refinement_accepts_one_provider_call_and_registers_a_checked_durable_root(
) -> Result<()> {
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    assert!(!h.task.agent.worktree_write_enabled);
    assert_eq!(h.task.agent.worktree_strategy, None);
    assert!(h.invoke().await?);
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 1);
    h.accepted_reply(&h.expected(), 2).await?;
    assert_eq!(
        agent_executions::find_by_stage(&h.pool, h.stage).await?[0].status,
        AgentStatus::Completed
    );
    let settlement:String=sqlx::query_scalar("SELECT f.output_settlement FROM agent_execution_runtime_facts f JOIN agent_executions a ON a.id=f.agent_execution_id WHERE a.stage_execution_id=$1")
        .bind(h.stage.to_string()).fetch_one(&h.pool).await?;
    assert_eq!(settlement, "valid_outputs_from_completed_execution");
    let roots:i64=sqlx::query_scalar("SELECT count(*) FROM workflow_proposal_draft_revisions WHERE run_id=$1 AND parent_revision_id IS NULL").bind(h.run.to_string()).fetch_one(&h.pool).await?;
    assert_eq!(
        roots, 1,
        "normal acceptance must retain the actual writer's root"
    );
    let checks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workflow_proposal_draft_checks WHERE run_id=$1")
            .bind(h.run.to_string())
            .fetch_one(&h.pool)
            .await?;
    assert!(
        checks > 0,
        "normal acceptance must record checks for its exact root hashes"
    );
    let counts: String = sqlx::query_scalar(
        "SELECT forge.field(checks_json,'$.coverage_counts') FROM workflow_proposal_draft_checks
         WHERE run_id=$1 AND CASE forge.field(checks_json,'$.passed') WHEN 'true' THEN 1::bigint WHEN 'false' THEN 0::bigint ELSE forge.field(checks_json,'$.passed')::bigint END=1 LIMIT 1",
    ).bind(h.run.to_string()).fetch_one(&h.pool).await?;
    let counts: Value = serde_json::from_str(&counts)?;
    for id in 1..=9 {
        assert_eq!(counts[format!("I{id}")]["backlog_items_addressed"], 1);
        for category in ["backlog_items_unresolved", "backlog_items_deferred", "backlog_items_disputed"] {
            assert_eq!(counts[format!("I{id}")][category], 0);
        }
    }
    let requests = h.adapter.requests.lock().unwrap();
    assert_eq!(requests[0].agent_id, "proposal_writer");
    assert_eq!(requests[0].p079_repair_canonical_paths, Some(Vec::new()));
    assert!(requests[0].expected_output_paths.is_empty());
    assert!(requests[0]
        .input_manifest
        .as_ref()
        .unwrap()
        .workflow_records()
        .unwrap()
        .iter()
        .any(|input| input.name == "score_lift_backlog" && input.content.contains("pass-A")));
    Ok(())
}

#[tokio::test]
async fn p114_unknown_coverage_id_stays_in_private_bytes_and_out_of_stage_failure() -> Result<()> {
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let original = h.expected();
    let mut coverage: Value = serde_json::from_str(&original[OUTPUTS[2]])?;
    let secrets = ["sk-P114-output-credential", "P114_opaque_assignment"];
    coverage["backlog_items_disputed"] = json!([secrets[0],
        {"id": format!("api_key={}", secrets[1])}]);
    let body = coverage.to_string();
    h.adapter
        .result
        .lock()
        .unwrap()
        .insert(OUTPUTS[2].into(), body.clone());
    let _ = h.invoke().await;
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    let stage: String =
        sqlx::query_scalar("SELECT validation_failure_json FROM stage_executions WHERE id=$1")
            .bind(h.stage.to_string())
            .fetch_one(&h.pool)
            .await?;
    let record: Value = serde_json::from_str(&stage)?;
    assert!(record["failure_summary"]
        .as_str()
        .is_some_and(|summary| !summary.is_empty()));
    assert!(record["output_results"].as_array().is_some_and(|rows| rows
        .iter()
        .any(|row| row["output_name"] == OUTPUTS[2] && row["status"] == "failed")));
    for secret in secrets {
        assert!(
            !stage.contains(secret),
            "ordinary stage report exposed {secret}"
        );
    }

    let hashes: String = sqlx::query_scalar(
        "SELECT output_hashes_json FROM workflow_proposal_draft_revisions WHERE run_id=$1",
    )
    .bind(h.run.to_string())
    .fetch_one(&h.pool)
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&hashes)?[OUTPUTS[2]],
        db::evidence_spool::sha256_hex(body.as_bytes())
    );
    if let Some(path) = std::env::var_os("CHAINWORKS_P114_TEST_MCP_FAILURE_TRACE") {
        std::fs::write(path, stage)?;
    }
    Ok(())
}

#[tokio::test]
async fn schema_valid_eight_of_nine_fails_while_corrected_nine_of_nine_is_accepted() -> Result<()> {
    let partial = Harness::new(REFINE, "fixture", 8, false, 1).await?;
    let _ = partial.invoke().await;
    assert_eq!(
        outputs::current_generation(&partial.pool, partial.run).await?,
        1,
        "8/9 coverage cannot publish"
    );
    assert_eq!(
        agent_executions::find_by_stage(&partial.pool, partial.stage).await?[0].status,
        AgentStatus::Failed
    );
    let corrected = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    assert!(corrected.invoke().await?);
    corrected.accepted_reply(&corrected.expected(), 2).await?;
    Ok(())
}

#[tokio::test]
async fn unsupported_production_codex_fails_with_permission_diagnostic_before_dispatch(
) -> Result<()> {
    let h = Harness::new(REFINE, "codex", 9, false, 1).await?;
    let result = h.invoke().await;
    assert!(
        result.is_err(),
        "unsupported production permission boundary must fail closed"
    );
    assert!(format!("{:#}", result.unwrap_err()).contains("repair_permission_unavailable"));
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 0);
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    assert_eq!(
        agent_executions::find_by_stage(&h.pool, h.stage).await?[0].status,
        AgentStatus::Failed
    );
    Ok(())
}

#[tokio::test]
async fn initial_draft_keeps_two_outputs_and_ordinary_writer_permissions() -> Result<()> {
    let h = Harness::new(INITIAL, "fixture", 0, false, 1).await?;
    assert_eq!(h.task.task_name, "draft_initial_proposal");
    assert!(h.task.agent.worktree_write_enabled);
    assert!(h.invoke().await?);
    h.accepted_reply(&h.expected(), 2).await?;
    let requests = h.adapter.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].worktree_write_enabled);
    assert_eq!(requests[0].p079_repair_canonical_paths, None);
    assert!(!requests[0]
        .input_manifest
        .as_ref()
        .unwrap()
        .workflow_records()
        .unwrap()
        .iter()
        .any(|input| input.name == "score_lift_backlog"));
    assert_eq!(h.task.outputs.len(), 2);
    assert!(outputs::read_at(&h.pool, h.run, OUTPUTS[2], 2)
        .await?
        .is_none());
    Ok(())
}

#[tokio::test]
async fn restart_after_real_writer_staging_accepts_original_root_without_second_provider_call(
) -> Result<()> {
    let mut h = Harness::new(REFINE, "fixture", 9, true, 1).await?;
    h.interrupt_after_staging().await?;
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 1);
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    h.recover_and_invoke().await?;
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        1,
        "the retained root must avoid a second writer call"
    );
    h.accepted_reply(&h.expected(), 2).await?;
    let attempts = agent_executions::find_by_stage(&h.pool, h.stage).await?;
    assert_eq!(attempts.len(), 2);
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt.status == AgentStatus::Completed)
            .count(),
        1
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt.status == AgentStatus::Cancelled)
            .count(),
        1
    );
    let roots:Vec<String>=sqlx::query_scalar("SELECT source_agent_execution_id FROM workflow_proposal_draft_revisions WHERE run_id=$1 AND parent_revision_id IS NULL")
        .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert_eq!(
        roots.len(),
        1,
        "restart must preserve the original root lineage"
    );
    assert_eq!(
        roots[0],
        h.adapter.requests.lock().unwrap()[0]
            .agent_execution_id
            .unwrap()
            .to_string()
    );
    Ok(())
}

#[tokio::test]
async fn changed_review_pass_never_delivers_prior_private_draft_bytes_to_retry() -> Result<()> {
    let mut h = Harness::new(REFINE, "fixture", 9, true, 2).await?;
    *h.adapter.result.lock().unwrap() = reply("pass-A", 9, "DRAFT_A_SENTINEL");
    h.interrupt_after_staging().await?;
    assert_eq!(h.commit_inputs("pass-B").await?, 2);
    *h.adapter.result.lock().unwrap() = reply("pass-B", 9, "DRAFT_B_SENTINEL");
    h.adapter
        .pause_before_staging_on_call
        .store(1, Ordering::SeqCst);
    h.adapter
        .stage_additional_on_call
        .store(2, Ordering::SeqCst);
    h.recover_and_interrupt_at(h.adapter.paused_before_staging.clone())
        .await?;
    let first_b = h.adapter.requests.lock().unwrap()[1]
        .agent_execution_id
        .unwrap();
    let first_b_staged:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_output_submissions WHERE run_id=$1 AND agent_execution_id=$2)")
        .bind(h.run.to_string()).bind(first_b.to_string()).fetch_one(&h.pool).await?;
    assert!(
        !first_b_staged,
        "the first pass-B request must be interrupted before staging"
    );
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 2);
    h.recover_and_interrupt_at(h.adapter.staged.clone()).await?;
    let staged_b = h.adapter.requests.lock().unwrap()[2]
        .agent_execution_id
        .unwrap();
    let private =
        outputs::read_submission(&h.pool, h.run, &h.stage.to_string(), &staged_b.to_string())
            .await?
            .context("retried pass B did not stage its own bytes")?;
    assert_eq!(private.expected_generation, 2);
    assert_eq!(private.outputs, h.expected());
    h.recover_and_invoke().await?;
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        3,
        "the final restoration must not send a fourth provider request"
    );
    h.accepted_reply(&h.expected(), 3).await?;
    let requests = h.adapter.requests.lock().unwrap();
    let first_records = requests[1]
        .input_manifest
        .as_ref()
        .unwrap()
        .workflow_records()
        .unwrap();
    let retry_records = requests[2]
        .input_manifest
        .as_ref()
        .unwrap()
        .workflow_records()
        .unwrap();
    assert_eq!(
        first_records, retry_records,
        "both pass-B requests must receive byte-identical pinned inputs"
    );
    for (request, records) in [(&requests[1], first_records), (&requests[2], retry_records)] {
        assert!(records
            .iter()
            .any(|input| input.name == "score_lift_backlog" && input.content.contains("pass-B")));
        assert!(!records
            .iter()
            .any(|input| input.name.starts_with("retained_draft/")
                || input.content.contains("DRAFT_A_SENTINEL")));
        assert!(!request.prompt.contains("DRAFT_A_SENTINEL"));
    }
    drop(requests);
    let settled = outputs::read_at(&h.pool, h.run, OUTPUTS[0], 3)
        .await?
        .unwrap();
    assert_ne!(settled.agent_execution_id, Some(first_b.to_string()));
    assert_ne!(settled.agent_execution_id, Some(staged_b.to_string()));
    for (name, bytes) in &private.outputs {
        let accepted = outputs::read_at(&h.pool, h.run, name, 3).await?.unwrap();
        assert_eq!(
            accepted.sha256,
            db::evidence_spool::sha256_hex(bytes.as_bytes())
        );
        assert_eq!(accepted.content, *bytes);
    }
    let attempts = agent_executions::find_by_stage(&h.pool, h.stage).await?;
    assert_eq!(attempts.len(), 4);
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt.status == AgentStatus::Cancelled)
            .count(),
        3
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt.status == AgentStatus::Completed)
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn changed_readset_at_same_generation_never_delivers_prior_private_draft_bytes() -> Result<()>
{
    let mut h = Harness::new(REFINE, "fixture", 9, true, 1).await?;
    *h.adapter.result.lock().unwrap() = reply("pass-A", 9, "DRAFT_A_SENTINEL");
    h.interrupt_after_staging().await?;
    // input.file is an absent, optional Idea input, intentionally outside the
    // workflow record store. Adding it changes the full readset without adding
    // any record/hash or advancing the accepted generation.
    let recovery = RecoveryService::new(h.pool.clone(), h.queue.clone(), event_bus::new_bus(64));
    Box::pin(recovery.run_startup_repair_and_drain()).await?;
    // Model an explicit next stage attempt, keeping source A's immutable
    // declaration and the generation unchanged. This is a new work item,
    // rather than the same-item crash restoration route tested separately.
    sqlx::query("UPDATE work_items SET status='cancelled' WHERE run_id=$1 AND status IN ('pending','running')")
        .bind(h.run.to_string()).execute(&h.pool).await?;
    sqlx::query("UPDATE stage_executions SET status='failed' WHERE id=$1")
        .bind(h.stage.to_string())
        .execute(&h.pool)
        .await?;
    h.stage = StageExecutionId::new();
    h.invoke_id = format!("p114-invoke:{}", h.stage);
    h.task.inputs.push("input.file".to_owned());
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,attempt_number,iteration) VALUES ($1,$2,$3,'Actual proposal writer retry','running',$4,2,1)")
        .bind(h.stage.to_string()).bind(h.run.to_string()).bind(REFINE).bind(chrono::Utc::now().to_rfc3339()).execute(&h.pool).await?;
    sqlx::query("UPDATE runs SET status='running' WHERE id=$1")
        .bind(h.run.to_string())
        .execute(&h.pool)
        .await?;
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    *h.adapter.result.lock().unwrap() = reply("pass-A", 9, "Current readset changes.");
    h.enqueue().await?;
    assert!(h.invoke().await?);
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        2,
        "a different readset requires a new writer call"
    );
    let requests = h.adapter.requests.lock().unwrap();
    let original = requests[0]
        .input_manifest
        .as_ref()
        .unwrap()
        .workflow_records()
        .unwrap();
    let retry = requests[1]
        .input_manifest
        .as_ref()
        .unwrap()
        .workflow_records()
        .unwrap();
    let present_hashes = |records: &[acp::input_context::WorkflowInput]| {
        records
            .iter()
            .filter(|input| !input.name.starts_with("retained_draft/"))
            .map(|input| (input.name.clone(), (input.generation, input.sha256.clone())))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(present_hashes(original), present_hashes(retry));
    assert!(!retry
        .iter()
        .any(|input| input.name.starts_with("retained_draft/")
            || input.content.contains("DRAFT_A_SENTINEL")));
    assert!(!requests[1].prompt.contains("DRAFT_A_SENTINEL"));
    drop(requests);
    h.accepted_reply(&h.expected(), 2).await?;
    Ok(())
}

#[tokio::test]
async fn ordinary_stage_retry_keeps_repaired_tip_and_spent_budget_without_new_author_call() -> Result<()> {
    let mut h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let expected = h.configure_notes_repair(3)?;
    h.interrupt_after_staging().await?;
    let before: (String, i64) = sqlx::query_as("SELECT root_revision_id,grants_issued FROM workflow_proposal_draft_heads WHERE run_id=$1")
        .bind(h.run.to_string()).fetch_one(&h.pool).await?;
    assert_eq!(before.1, 1);
    let recovery = RecoveryService::new(h.pool.clone(), h.queue.clone(), event_bus::new_bus(64));
    Box::pin(recovery.run_startup_repair_and_drain()).await?;
    sqlx::query("UPDATE work_items SET status='cancelled' WHERE run_id=$1 AND status IN ('pending','running')")
        .bind(h.run.to_string()).execute(&h.pool).await?;
    sqlx::query("UPDATE stage_executions SET status='failed' WHERE id=$1")
        .bind(h.stage.to_string()).execute(&h.pool).await?;
    h.stage = StageExecutionId::new();
    h.invoke_id = format!("p114-invoke:{}", h.stage);
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at,attempt_number,iteration) VALUES ($1,$2,$3,'Actual proposal writer retry','running',$4,2,1)")
        .bind(h.stage.to_string()).bind(h.run.to_string()).bind(REFINE)
        .bind(chrono::Utc::now().to_rfc3339()).execute(&h.pool).await?;
    sqlx::query("UPDATE runs SET status='running' WHERE id=$1").bind(h.run.to_string()).execute(&h.pool).await?;
    h.adapter.repair_crash_mode.store(0, Ordering::SeqCst);
    h.enqueue().await?;
    assert!(h.invoke().await?);
    h.accepted_reply(&expected, 2).await?;
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 2, "one full and one short call before retry; no third send");
    let budgets: Vec<(String, i64)> = sqlx::query_as("SELECT root_revision_id,grants_issued FROM workflow_proposal_draft_heads WHERE run_id=$1")
        .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert_eq!(budgets, [before]);
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM workflow_proposal_draft_successors WHERE run_id=$1 AND stage_execution_id=$2")
        .bind(h.run.to_string()).bind(h.stage.to_string()).fetch_one(&h.pool).await?;
    assert_eq!(links, 1);
    Ok(())
}

#[tokio::test]
async fn p114_ordinary_pass_repairs_existing_wrong_coverage_shape_and_keeps_other_hashes() -> Result<()> {
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let expected = h.expected();
    let mut invalid: Value = serde_json::from_str(&expected[OUTPUTS[2]])?;
    invalid["backlog_items_addressed"] = json!("I1");
    h.adapter.result.lock().unwrap().insert(OUTPUTS[2].into(), invalid.to_string());
    h.adapter.amend_format_defect.store(true, Ordering::SeqCst);

    assert!(h.invoke().await?);
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 2);
    h.accepted_reply(&expected, 2).await?;

    let revisions: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT draft_revision_id,parent_revision_id,output_hashes_json
         FROM workflow_proposal_draft_revisions WHERE run_id=$1 ORDER BY (parent_revision_id IS NOT NULL),created_at,draft_revision_id",
    ).bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert_eq!(revisions.len(), 2);
    assert_eq!(revisions[1].1.as_deref(), Some(revisions[0].0.as_str()));
    let root: Value = serde_json::from_str(&revisions[0].2)?;
    let child: Value = serde_json::from_str(&revisions[1].2)?;
    assert_eq!(root[OUTPUTS[0]], child[OUTPUTS[0]]);
    assert_eq!(root[OUTPUTS[1]], child[OUTPUTS[1]]);
    assert_ne!(root[OUTPUTS[2]], child[OUTPUTS[2]]);
    Ok(())
}

#[tokio::test]
async fn normal_executor_repairs_one_missing_field_without_regenerating_three_outputs() -> Result<()>
{
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let expected = h.configure_notes_repair(0)?;
    assert!(h.invoke().await?);
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        2,
        "one root result plus one field-only correction"
    );
    h.accepted_reply(&expected, 2).await?;
    let settlement:String=sqlx::query_scalar("SELECT f.output_settlement FROM agent_execution_runtime_facts f JOIN agent_executions a ON a.id=f.agent_execution_id WHERE a.stage_execution_id=$1")
        .bind(h.stage.to_string()).fetch_one(&h.pool).await?;
    assert_eq!(settlement, "valid_outputs_from_repair");
    let revisions:Vec<(String,Option<String>,String)>=sqlx::query_as("SELECT draft_revision_id,parent_revision_id,output_hashes_json FROM workflow_proposal_draft_revisions WHERE run_id=$1 ORDER BY (parent_revision_id IS NOT NULL),created_at,draft_revision_id")
        .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert_eq!(revisions.len(), 2);
    assert_eq!(revisions[0].1, None);
    assert_eq!(revisions[1].1.as_deref(), Some(revisions[0].0.as_str()));
    let root_hashes: Value = serde_json::from_str(&revisions[0].2)?;
    let child_hashes: Value = serde_json::from_str(&revisions[1].2)?;
    for name in &OUTPUTS[..2] {
        assert_eq!(
            root_hashes[name], child_hashes[name],
            "{name} must retain its original bytes"
        );
    }
    assert_ne!(root_hashes[OUTPUTS[2]], child_hashes[OUTPUTS[2]]);
    let checked:Vec<(String,i64)>=sqlx::query_as("SELECT draft_revision_id,CASE forge.field(checks_json,'$.passed') WHEN 'true' THEN 1::bigint WHEN 'false' THEN 0::bigint ELSE forge.field(checks_json,'$.passed')::bigint END FROM workflow_proposal_draft_checks WHERE run_id=$1")
        .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert!(
        checked.contains(&(revisions[0].0.clone(), 0)),
        "root failure must be retained: {checked:?}"
    );
    assert!(
        checked.contains(&(revisions[1].0.clone(), 1)),
        "child success must be retained: {checked:?}"
    );
    let publications:i64=sqlx::query_scalar("SELECT count(*) FROM workflow_output_generations WHERE run_id=$1 AND agent_execution_id IS NOT NULL")
        .bind(h.run.to_string()).fetch_one(&h.pool).await?;
    assert_eq!(publications, 1);
    let requests = h.adapter.requests.lock().unwrap();
    assert!(requests[1].prompt.contains("AMENDMENT_RESPONSE_TEMPLATE"));
    assert_eq!(requests[1].p079_repair_canonical_paths, Some(Vec::new()));
    assert_eq!(
        requests[0]
            .input_manifest
            .as_ref()
            .unwrap()
            .workflow_records(),
        requests[1]
            .input_manifest
            .as_ref()
            .unwrap()
            .workflow_records()
    );
    Ok(())
}

#[tokio::test]
async fn accepted_repaired_child_and_work_completion_commit_as_one_transaction() -> Result<()> {
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let expected = h.configure_notes_repair(0)?;
    // A deferred PostgreSQL constraint inspects the exact generation when
    // COMMIT runs, before an outer queue handler could finish the attempt.
    let completed=crate::pg_fixture::WriteProbe::at_commit(&h.pool,"workflow_output_generations","INSERT",
        "NEW.agent_execution_id IS NOT NULL",
        "IF NOT EXISTS(SELECT 1 FROM public.work_items w JOIN public.work_item_completions c
            ON c.store_id=w.store_id AND c.work_item_id=w.id AND c.attempt_count=w.attempt_count
            WHERE w.store_id=NEW.store_id AND w.run_id=NEW.run_id AND w.kind='invoke_agent'
              AND c.agent_execution_id=NEW.agent_execution_id AND w.status='completed'
              AND w.xmin=c.xmin AND c.xmin=pg_current_xact_id()::xid)
         THEN RAISE EXCEPTION 'attempt not completed at commit'; END IF;
         INSERT INTO @log@(entry) VALUES(NEW.agent_execution_id)",true).await?;
    assert!(h.invoke().await?, "accepted bytes and queue completion must share COMMIT");
    assert_eq!(completed.entries().await?.len(),1);
    completed.remove().await?;
    h.accepted_reply(&expected, 2).await?;
    let state: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
        .bind(&h.invoke_id).fetch_one(&h.pool).await?;
    assert_eq!(state, "completed");
    let advances: i64 = sqlx::query_scalar("SELECT count(*) FROM work_items WHERE id=$1")
        .bind(format!("advance-after-invoke:{}", h.invoke_id)).fetch_one(&h.pool).await?;
    assert_eq!(advances, 1, "acceptance enqueues one attempt-bound advancement");
    Ok(())
}

#[tokio::test]
async fn native_file_writer_publishes_actual_private_files_manifest_index_and_cohort() -> Result<()> {
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    h.enable_file_control().await?;
    assert!(h.invoke().await?);
    h.accepted_reply(&h.expected(), 2).await?;
    let bundle = engine::workflow_bundle::pin_runtime_at(&h.pool, h.run, 2).await?
        .context("file writer must publish an accepted native manifest, not just API objects")?;
    assert_eq!(bundle.generation, 2);
    let request = h.adapter.requests.lock().unwrap()[0].clone();
    assert_eq!(request.expected_output_paths.len(), 3);
    for (name, body) in h.expected() {
        assert_eq!(bundle.read(&name)?, body);
    }
    let root = db::repos::runs::find_by_id(&h.pool, h.run).await?.unwrap().workspace_root;
    for path in &request.expected_output_paths {
        assert!(!PathBuf::from(path).starts_with(&root), "provider writes must stay outside the source worktree");
    }
    let completed: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
        .bind(&h.invoke_id).fetch_one(&h.pool).await?;
    assert_eq!(completed, "completed");
    assert_eq!(db::repos::p114_rollout::metrics(&h.pool, Some(h.run)).await?.p114_bundle_publications_total, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires explicitly selected installed Ollama digest; two real local inference calls"]
async fn p114_ollama_text_real_stock_task_api_and_native_file() -> Result<()> {
    let mut receipts = Vec::new();
    for file in [false, true] {
        let mut h = Harness::new(REFINE, "ollama_text", 9, false, 1).await?;
        if file { h.enable_file_control().await?; }
        h.freeze_ollama_binding().await?;
        assert!(h.invoke().await?);
        h.accepted_reply(&h.expected(), 2).await?;
        assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 0, "real default manager must not dispatch the fixture");
        let (kind, ended, pid): (String, Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT process_kind,terminated_at,process_id FROM workflow_proposal_provider_processes WHERE run_id=$1")
            .bind(h.run.to_string()).fetch_one(&h.pool).await?;
        assert_eq!(kind, "bounded_model_api");
        assert!(ended.is_some());
        assert!(pid.is_none());
        let metrics = db::repos::p114_rollout::metrics(&h.pool, Some(h.run)).await?;
        assert_eq!(metrics.p114_author_calls_total, 1);
        let mut hashes = BTreeMap::new();
        for (name, body) in h.expected() {
            let record = outputs::read_at(&h.pool, h.run, &name, 2).await?.unwrap();
            if file {
                let pinned = engine::workflow_bundle::pin_runtime_at(&h.pool, h.run, 2).await?.unwrap();
                assert_eq!(pinned.read(&name)?, body);
            }
            hashes.insert(name, record.sha256);
        }
        receipts.push(json!({"file_control":file,"model":acp::adapters::ollama_text::PINNED_MODEL,
            "generation":2,"output_hashes":hashes,"process_kind":kind,"terminated_at":ended,
            "author_calls":metrics.p114_author_calls_total,"bundle_publications":metrics.p114_bundle_publications_total}));
        println!("P114 real default-manager stock task file_control={file}: generation=2, all three exact outputs");
    }
    if let Some(path) = std::env::var_os("CHAINWORKS_P114_REAL_PROVIDER_EVIDENCE") {
        crate::parity_control::write_atomic_json(Path::new(&path), &json!({"cases":receipts}))?;
    }
    Ok(())
}

#[tokio::test]
async fn native_file_writer_rejects_partial_files_and_bad_direct_ref_without_api_fallback() -> Result<()> {
    for mode in [1, 2, 4, 5, 6, 7, 8] {
        let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
        h.enable_file_control().await?;
        h.adapter.file_result_mode.store(mode, Ordering::SeqCst);
        assert!(h.invoke().await.is_err(), "incomplete or unverified private files must be rejected");
        assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
        let manifests: i64 = sqlx::query_scalar("SELECT count(*) FROM p114_native_file_bundles WHERE run_id=$1")
            .bind(h.run.to_string()).fetch_one(&h.pool).await?;
        assert_eq!(manifests, 0);
        let roots: i64 = sqlx::query_scalar("SELECT count(*) FROM workflow_output_submissions WHERE run_id=$1")
            .bind(h.run.to_string()).fetch_one(&h.pool).await?;
        assert_eq!(roots, 0, "bad file receipts cannot stage a private root");
        assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 1);
    }
    Ok(())
}

#[tokio::test]
async fn native_file_staged_repaired_child_recovers_without_reopening_provider_files() -> Result<()> {
    let mut h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    h.enable_file_control().await?;
    let expected = h.configure_notes_repair(3)?;
    h.interrupt_after_staging().await?;
    let original_files = h.adapter.requests.lock().unwrap()[0].expected_output_paths.clone();
    assert_eq!(original_files.len(), 3);
    // The durable draft, rather than mutable provider files, is recovery input.
    for path in original_files { std::fs::write(path, b"subsequently unavailable provider file")?; }
    h.adapter.repair_crash_mode.store(0, Ordering::SeqCst);
    h.recover_and_invoke().await?;
    h.accepted_reply(&expected, 2).await?;
    let pinned = engine::workflow_bundle::pin_runtime_at(&h.pool, h.run, 2).await?.unwrap();
    for (name, body) in expected { assert_eq!(pinned.read(&name)?, body); }
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 2, "no new full or short send after restart");
    let lineage: (String, String) = sqlx::query_as("SELECT forge.field(manifest_json,'$.source_agent_execution_id'),forge.field(manifest_json,'$.settling_agent_execution_id') FROM p114_native_file_bundles WHERE run_id=$1")
        .bind(h.run.to_string()).fetch_one(&h.pool).await?;
    assert_ne!(lineage.0, lineage.1);
    Ok(())
}

#[tokio::test]
async fn native_file_publication_failure_holds_advance_and_startup_repairs_accepted_manifest() -> Result<()> {
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    h.enable_file_control().await?;
    let run = db::repos::runs::find_by_id(&h.pool, h.run).await?.unwrap();
    let base = engine::workflow_bundle::runtime_export_root(&run)?
        .join(format!("evidence/runs/{}/native-workflow-bundles", h.run));
    let obstruction = base.join("current.json");
    std::fs::create_dir_all(&obstruction)?;
    std::fs::write(obstruction.join("obstruction"), b"blocks atomic pointer replacement")?;
    assert!(h.invoke().await?);
    h.accepted_reply(&h.expected(), 2).await?;
    assert!(engine::workflow_bundle::pin_runtime_at(&h.pool, h.run, 2).await.is_err());
    let published: Option<String> = sqlx::query_scalar("SELECT published_at FROM p114_native_file_bundles WHERE run_id=$1")
        .bind(h.run.to_string()).fetch_one(&h.pool).await?;
    assert!(published.is_none());
    assert_eq!(db::repos::p114_rollout::metrics(&h.pool, Some(h.run)).await?.p114_bundle_publications_total, 0);
    // The real queued advancement must remain pending at this file boundary.
    let advance_id = format!("advance-after-invoke:{}", h.invoke_id);
    // The scheduler makes an enqueue eligible on its next whole-second tick.
    // Wait for this exact queued attempt to record its hold.
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            h.executor.process_next_item().await?;
            let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM work_items
                WHERE id=$1 AND status='pending' AND last_error='p114_file_export_pending')")
                .bind(&advance_id).fetch_one(&h.pool).await?;
            if held { return anyhow::Ok(()); }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await??;
    let advance: (String, Option<String>) = sqlx::query_as("SELECT status,last_error FROM work_items WHERE id=$1")
        .bind(format!("advance-after-invoke:{}", h.invoke_id)).fetch_one(&h.pool).await?;
    assert_eq!(advance.0, "pending");
    assert_eq!(advance.1.as_deref(), Some("p114_file_export_pending"));
    std::fs::remove_dir_all(&obstruction)?;
    let recovery = RecoveryService::new(h.pool.clone(), h.queue.clone(), event_bus::new_bus(64));
    Box::pin(recovery.run_startup_repair_and_drain()).await?;
    let pinned = engine::workflow_bundle::pin_runtime_at(&h.pool, h.run, 2).await?.unwrap();
    for (name, body) in h.expected() { assert_eq!(pinned.read(&name)?, body); }
    assert_eq!(db::repos::p114_rollout::metrics(&h.pool, Some(h.run)).await?.p114_bundle_publications_total, 1);
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 1, "export repair never calls author");
    Ok(())
}

#[tokio::test]
async fn malformed_amendment_uuid_is_rejected_then_repaired_with_fenced_diagnostics() -> Result<()>
{
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let expected = h.configure_notes_repair(0)?;
    h.adapter
        .malformed_first_patch_uuid
        .store(true, Ordering::SeqCst);
    assert!(h.invoke().await?);
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        3,
        "one root plus the rejected and corrected patch responses"
    );
    h.accepted_reply(&expected, 2).await?;

    let requests = h.adapter.requests.lock().unwrap();
    let amendment_template = |request: &ExecutionRequest| -> Result<drafts::AmendDraft> {
        let text = request
            .prompt
            .split_once("AMENDMENT_RESPONSE_TEMPLATE\n")
            .context("repair prompt omitted its authority template")?
            .1;
        let envelope = serde_json::Deserializer::from_str(text)
            .into_iter::<Value>()
            .next()
            .context("repair authority template was empty")??;
        Ok(serde_json::from_value(
            envelope["CHAINWORKS_OUTPUT"]["proposal_draft_amendment"].clone(),
        )?)
    };
    let first = amendment_template(&requests[1])?;
    let second = amendment_template(&requests[2])?;
    assert_eq!(first.basis.run_id, h.run);
    assert_eq!(first.basis, second.basis);
    assert_eq!(first.parent_revision_id, second.parent_revision_id);
    assert_eq!(first.parent_hashes, second.parent_hashes);
    assert_eq!(
        first.current_stage_execution_id,
        second.current_stage_execution_id
    );
    assert_eq!(
        first.current_agent_execution_id,
        second.current_agent_execution_id
    );
    assert_ne!(first.grant_id, second.grant_id);
    let reflected: Vec<_> = requests[2]
        .prompt
        .split("<<<UNTRUSTED_VALIDATOR_ERROR>>>")
        .skip(1)
        .filter_map(|text| text.split_once("<<<END_UNTRUSTED_VALIDATOR_ERROR>>>"))
        .map(|(body, _)| body)
        .collect();
    assert!(
        reflected.iter().any(|body| body.contains("/basis/run_id")),
        "the second patch must receive its rejected UUID field as P079-fenced evidence"
    );
    assert!(requests[2].prompt.contains(&h.run.to_string()));
    for request in &requests[1..] {
        assert_eq!(request.p079_repair_canonical_paths, Some(Vec::new()));
        assert_eq!(request.agent_id, "proposal_writer");
        assert!(!request.worktree_write_enabled);
    }
    drop(requests);

    let sends: Vec<(String, String)> = sqlx::query_as(
        "SELECT reconciliation_outcome,result_json FROM workflow_proposal_draft_dispatches WHERE run_id=$1 ORDER BY sent_at,grant_id",
    )
    .bind(h.run.to_string())
    .fetch_all(&h.pool)
    .await?;
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].0, "rejected");
    assert_eq!(sends[1].0, "applied");
    let returned_amendment = |record: &str| -> Result<Value> {
        let response: Value = serde_json::from_str(record)?;
        let bytes: Vec<u8> =
            serde_json::from_value(response["returned_outputs"][0]["content"].clone())?;
        Ok(serde_json::from_slice(&bytes)?)
    };
    let rejected = returned_amendment(&sends[0].1)?;
    assert!(serde_json::from_value::<drafts::AmendDraft>(rejected.clone()).is_err());
    let mut invalid_run = h.run.to_string();
    invalid_run.pop();
    assert_eq!(rejected["basis"]["run_id"], invalid_run);
    assert_eq!(
        returned_amendment(&sends[1].1)?["basis"]["run_id"],
        h.run.to_string()
    );
    let revisions: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT draft_revision_id,parent_revision_id,output_hashes_json FROM workflow_proposal_draft_revisions WHERE run_id=$1 ORDER BY (parent_revision_id IS NOT NULL),created_at,draft_revision_id",
    )
    .bind(h.run.to_string())
    .fetch_all(&h.pool)
    .await?;
    assert_eq!(
        revisions.len(),
        2,
        "the malformed response creates no child"
    );
    assert_eq!(revisions[0].1, None);
    assert_eq!(revisions[1].1.as_deref(), Some(revisions[0].0.as_str()));
    assert_eq!(first.parent_revision_id, revisions[0].0);
    let root: BTreeMap<String, String> = serde_json::from_str(&revisions[0].2)?;
    let child: BTreeMap<String, String> = serde_json::from_str(&revisions[1].2)?;
    assert_eq!(first.parent_hashes, root);
    for name in &OUTPUTS[..2] {
        assert_eq!(root[*name], child[*name]);
        assert_eq!(
            child[*name],
            db::evidence_spool::sha256_hex(expected[*name].as_bytes())
        );
    }
    assert_ne!(root[OUTPUTS[2]], child[OUTPUTS[2]]);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workflow_proposal_draft_receipts WHERE run_id=$1")
            .bind(h.run.to_string())
            .fetch_one(&h.pool)
            .await?;
    assert_eq!(receipts, 1);
    let budget: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT budget_limit,grants_issued FROM workflow_proposal_draft_heads WHERE run_id=$1",
    )
    .bind(h.run.to_string())
    .fetch_all(&h.pool)
    .await?;
    assert_eq!(budget, [(2, 2)], "the rejected patch consumes its attempt");
    Ok(())
}

#[tokio::test]
async fn restart_consumes_recorded_patch_response_without_another_provider_send() -> Result<()> {
    let mut h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let expected = h.configure_notes_repair(2)?;
    h.interrupt_after_staging().await?;
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 2);
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    h.recover_and_invoke().await?;
    h.accepted_reply(&expected, 2).await?;
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        2,
        "a saved response is replayed, never resent"
    );
    let dispatches:Vec<(Option<String>,Option<String>)>=sqlx::query_as("SELECT result_json,reconciliation_outcome FROM workflow_proposal_draft_dispatches WHERE run_id=$1")
        .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert_eq!(dispatches.len(), 1);
    assert!(dispatches[0].0.is_some());
    assert_eq!(dispatches[0].1.as_deref(), Some("applied"));
    let revision_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workflow_proposal_draft_revisions WHERE run_id=$1")
            .bind(h.run.to_string())
            .fetch_one(&h.pool)
            .await?;
    assert_eq!(revision_count, 2);
    Ok(())
}

#[tokio::test]
async fn restart_holds_unknown_prior_send_without_refunding_budget_or_sending_again() -> Result<()>
{
    let mut h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    h.configure_notes_repair(1)?;
    h.interrupt_after_staging().await?;
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 2);
    assert!(
        h.recover_and_invoke().await.is_err(),
        "unknown provider outcome must hold acceptance"
    );
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 2);
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    let held:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_proposal_draft_checks WHERE run_id=$1 AND forge.field(checks_json,'$.failure_summary')='p114_repair_send_requires_reconciliation')")
        .bind(h.run.to_string()).fetch_one(&h.pool).await?;
    assert!(held, "hold must identify the unresolved send");
    let budget: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT budget_limit,grants_issued FROM workflow_proposal_draft_heads WHERE run_id=$1",
    )
    .bind(h.run.to_string())
    .fetch_all(&h.pool)
    .await?;
    assert_eq!(budget, [(2, 1)]);
    let unknown:i64=sqlx::query_scalar("SELECT count(*) FROM workflow_proposal_draft_dispatches WHERE run_id=$1 AND result_json IS NULL AND reconciled_at IS NULL")
        .bind(h.run.to_string()).fetch_one(&h.pool).await?;
    assert_eq!(unknown, 1);
    Ok(())
}

#[tokio::test]
async fn double_restart_keeps_original_root_child_and_budget_after_intermediate_submission(
) -> Result<()> {
    let mut h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let expected = h.configure_notes_repair(3)?;
    h.interrupt_after_staging().await?;
    let original = h.adapter.requests.lock().unwrap()[0]
        .agent_execution_id
        .unwrap()
        .to_string();
    let recovery = RecoveryService::new(h.pool.clone(), h.queue.clone(), event_bus::new_bus(64));
    Box::pin(recovery.run_startup_repair_and_drain()).await?;
    h.due().await?;
    let middle = engine::executor::claim_next_invoke_agent_with_start(&h.pool)
        .await?
        .context("first restart did not claim its normal invocation")?;
    assert_eq!(middle.work_item_id, h.invoke_id);
    // Seed the durable middle checkpoint through the same public persistence
    // boundary used by the executor, before its validation/acceptance resumes.
    sqlx::query("UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('workflow_data_plane','forge_api_v1','workflow_output_generation',1,'workflow_output_execution',$1::text))::text WHERE id=$2 AND status='running' AND forge.field(payload_json,'$.p058_claimed.agent_execution_id')=$1")
        .bind(middle.agent_execution_id.to_string()).bind(&h.invoke_id).execute(&h.pool).await?;
    let retained = outputs::interrupted_submission(
        &h.pool,
        h.run,
        &h.stage.to_string(),
        &h.invoke_id,
        &middle.agent_execution_id.to_string(),
        1,
    )
    .await?
    .context("first restart lost its original submission")?;
    assert_eq!(retained.agent_execution_id, original);
    outputs::submit(
        &h.pool,
        &CommitOutputs {
            run_id: h.run,
            stage_execution_id: &h.stage.to_string(),
            agent_execution_id: Some(&middle.agent_execution_id.to_string()),
            expected_generation: 1,
            idempotency_key: &format!("fixture-middle-copy:{}", middle.agent_execution_id),
            inputs: &h.task.inputs,
            outputs: &retained.outputs,
        },
    )
    .await?;
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    h.recover_and_invoke().await?;
    h.accepted_reply(&expected, 2).await?;
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        2,
        "neither restart may regenerate or resend the correction"
    );
    let roots:Vec<String>=sqlx::query_scalar("SELECT source_agent_execution_id FROM workflow_proposal_draft_revisions WHERE run_id=$1 AND parent_revision_id IS NULL")
        .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert_eq!(roots, [original]);
    let revisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workflow_proposal_draft_revisions WHERE run_id=$1")
            .bind(h.run.to_string())
            .fetch_one(&h.pool)
            .await?;
    assert_eq!(
        revisions, 2,
        "the original root and child must remain the only revisions"
    );
    let budget: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT budget_limit,grants_issued FROM workflow_proposal_draft_heads WHERE run_id=$1",
    )
    .bind(h.run.to_string())
    .fetch_all(&h.pool)
    .await?;
    assert_eq!(budget, [(2, 1)]);
    let attempts = agent_executions::find_by_stage(&h.pool, h.stage).await?;
    assert_eq!(attempts.len(), 3);
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt.status == AgentStatus::Cancelled)
            .count(),
        2
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt.status == AgentStatus::Completed)
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn semantic_stderr_repair_updates_three_outputs_and_preserves_passing_status_check(
) -> Result<()> {
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let fixture = semantic_fixture();
    let pass = fixture["backlog"]["review_pass_id"].as_str().unwrap();
    assert_eq!(
        h.commit_inputs_with_backlog(pass, Some(&fixture["backlog"]))
            .await?,
        2
    );
    let before = semantic_bundle(&fixture, "status_fixed");
    let after = semantic_bundle(&fixture, "all_fixed");
    *h.adapter.result.lock().unwrap() = encode_bundle(&before);
    *h.adapter.semantic_target.lock().unwrap() = Some(after.clone());
    assert!(h.invoke().await?);
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        2,
        "one root result plus one coherent semantic amendment"
    );
    h.accepted_reply(&encode_bundle(&after), 3).await?;
    let checks: Vec<String> =
        sqlx::query_scalar("SELECT checks_json FROM workflow_proposal_draft_checks WHERE run_id=$1")
            .bind(h.run.to_string())
            .fetch_all(&h.pool)
            .await?;
    let evidence: Vec<Value> = checks
        .iter()
        .map(|text| serde_json::from_str::<Value>(text).unwrap())
        .flat_map(|check| {
            check["semantic_checks"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    let reliability: Vec<_> = evidence
        .iter()
        .filter(|check| check["issue_id"] == "P070-REL-R14-001")
        .collect();
    assert!(reliability
        .iter()
        .any(|check| !check["failures"].as_array().unwrap().is_empty()));
    assert!(reliability
        .iter()
        .any(|check| check["failures"].as_array().unwrap().is_empty()));
    assert!(
        evidence
            .iter()
            .filter(|check| check["issue_id"] == "P070-OBS-R14-001")
            .all(|check| check["failures"].as_array().unwrap().is_empty()),
        "the repair must preserve the already passing status witness"
    );
    let backlog = outputs::read_at(&h.pool, h.run, "score_lift_backlog", 2)
        .await?
        .unwrap();
    assert!(!evidence.is_empty());
    for check in &evidence {
        assert_eq!(check["output_hashes"].as_object().unwrap().len(), 3);
        assert_eq!(
            check["source_input_hashes"]["score_lift_backlog"],
            backlog.sha256
        );
        assert_eq!(check["implementation_sha256"].as_str().unwrap().len(), 64);
    }
    let hashes:Vec<String>=sqlx::query_scalar("SELECT output_hashes_json FROM workflow_proposal_draft_revisions WHERE run_id=$1 ORDER BY (parent_revision_id IS NOT NULL),created_at,draft_revision_id")
        .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert_eq!(hashes.len(), 2);
    let root: Value = serde_json::from_str(&hashes[0])?;
    let child: Value = serde_json::from_str(&hashes[1])?;
    for name in OUTPUTS {
        assert_ne!(
            root[name], child[name],
            "{name} must participate in the atomic semantic correction"
        );
    }
    Ok(())
}

#[tokio::test]
async fn semantic_false_status_claim_remains_held_after_bounded_author_amendments() -> Result<()> {
    let h = Harness::new(REFINE, "fixture", 9, false, 1).await?;
    let fixture = semantic_fixture();
    let pass = fixture["backlog"]["review_pass_id"].as_str().unwrap();
    h.commit_inputs_with_backlog(pass, Some(&fixture["backlog"]))
        .await?;
    let mut false_claim = semantic_bundle(&fixture, "status_fixed");
    false_claim.get_mut(OUTPUTS[1]).unwrap()["changes"][1] =
        json!({"id":"P070-OBS-R14-001","change":"rollout_contract_v1 now separates status_vocabulary from decision_vocabulary."});
    *h.adapter.result.lock().unwrap() = encode_bundle(&false_claim);
    *h.adapter.semantic_target.lock().unwrap() = Some(false_claim);
    assert!(
        h.invoke().await.is_err(),
        "a false semantic closure cannot complete its invocation"
    );
    assert_eq!(
        outputs::current_generation(&h.pool, h.run).await?,
        2,
        "no writer generation may be accepted"
    );
    let calls = h.adapter.calls.load(Ordering::SeqCst);
    assert!(
        (2..=3).contains(&calls),
        "the original result permits at most two charged corrections"
    );
    let checks: Vec<String> =
        sqlx::query_scalar("SELECT checks_json FROM workflow_proposal_draft_checks WHERE run_id=$1")
            .bind(h.run.to_string())
            .fetch_all(&h.pool)
            .await?;
    assert!(checks
        .iter()
        .map(|text| serde_json::from_str::<Value>(text).unwrap())
        .any(|check| check["semantic_checks"]
            .as_array()
            .is_some_and(|entries| entries
                .iter()
                .any(|entry| entry["issue_id"] == "P070-OBS-R14-001"
                    && !entry["failures"].as_array().unwrap().is_empty()))));
    let budget: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT budget_limit,grants_issued FROM workflow_proposal_draft_heads WHERE run_id=$1",
    )
    .bind(h.run.to_string())
    .fetch_all(&h.pool)
    .await?;
    assert_eq!(budget, [(2, (calls - 1) as i64)]);
    assert_eq!(
        agent_executions::find_by_stage(&h.pool, h.stage).await?[0].status,
        AgentStatus::Failed
    );
    Ok(())
}

#[tokio::test]
async fn old_writable_snapshot_is_held_for_write_reconciliation_after_interruption() -> Result<()> {
    let mut h = Harness::new_with_mode(REFINE, "fixture", 9, true, 1, false).await?;
    assert!(h.task.agent.worktree_write_enabled);
    h.interrupt_after_staging().await?;
    let error = h
        .recover_and_invoke()
        .await
        .expect_err("old write-enabled snapshots cannot auto-accept retained bytes");
    assert!(
        format!("{error:#}").contains("restore_requires_write_reconciliation"),
        "{error:#}"
    );
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 1);
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    Ok(())
}

#[tokio::test]
async fn active_stock_escalation_policy_restores_only_accounted_staged_writer() -> Result<()> {
    let mut h = Harness::new(REFINE, "fixture", 9, true, 1).await?;
    h.enable_writer_escalation().await?;
    h.interrupt_after_staging().await?;
    h.recover_and_invoke().await?;
    h.accepted_reply(&h.expected(), 2).await?;
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 1,
        "stock policy permits accounted read-only staging recovery without a new author call");
    Ok(())
}

#[tokio::test]
async fn active_stock_escalation_policy_still_holds_unaccounted_provider_process() -> Result<()> {
    let mut h = Harness::new(REFINE, "fixture", 9, true, 1).await?;
    h.enable_writer_escalation().await?;
    h.interrupt_after_staging().await?;
    sqlx::query("DELETE FROM workflow_proposal_provider_processes WHERE run_id=$1")
        .bind(h.run.to_string()).execute(&h.pool).await?;
    let error = h
        .recover_and_invoke()
        .await
        .expect_err("P058 must hold its active provider ledger at startup");
    assert!(
        format!("{error:#}").contains("p058_startup_force_detach_replay"),
        "{error:#}"
    );
    let statuses:(String,String,String)=sqlx::query_as("SELECT r.status,s.status,w.status FROM work_items w JOIN runs r ON r.id=w.run_id JOIN stage_executions s ON s.id=forge.field(w.payload_json,'$.stage_execution_id') WHERE w.id=$1")
        .bind(&h.invoke_id).fetch_one(&h.pool).await?;
    assert_eq!(
        statuses,
        ("blocked".into(), "failed".into(), "cancelled".into())
    );
    assert_eq!(h.adapter.calls.load(Ordering::SeqCst), 1);
    assert_eq!(outputs::current_generation(&h.pool, h.run).await?, 1);
    Ok(())
}

/// This ignored helper is run only by the owned-child SIGKILL test below. It
/// exercises the same executor/SQLite code, with a deterministic ACP adapter.
#[cfg(feature = "p114-crash-proof")]
#[tokio::test]
#[ignore = "owned native-file subprocess helper"]
async fn p114_native_file_crash_child() -> Result<()> {
    let parent = PathBuf::from(std::env::var_os("CHAINWORKS_P114_CRASH_PROOF_DIRECTORY").unwrap());
    let point = std::env::var("CHAINWORKS_P114_CRASH_PROOF_POINT")?;
    let directory = tempfile::Builder::new().prefix("native-file-child-").tempdir_in(&parent)?;
    let h = Harness::new_with_directory(directory, REFINE, "fixture", 9, false, 1, true).await?;
    h.enable_file_control().await?;
    let expected = h.configure_notes_repair(0)?;
    *h.adapter.call_log.lock().unwrap() = Some(parent.join("provider-calls.jsonl"));
    let setup = json!({"database_url":h.database_url,"run_id":h.run,"stage_execution_id":h.stage,
        "invoke_id":h.invoke_id,"expected_outputs":expected});
    crate::parity_control::write_atomic_json(&parent.join("setup.json"), &setup)?;
    if point == "during_second_file" {
        h.adapter.file_result_mode.store(3, Ordering::SeqCst);
        *h.adapter.crash_marker.lock().unwrap() = Some((parent.join("checkpoint.json"), setup));
    }
    h.invoke().await?;
    anyhow::bail!("native owned child returned before its selected crash cutpoint")
}

#[cfg(all(unix, feature = "p114-crash-proof"))]
#[tokio::test]
async fn p114_native_owned_crash_cutpoints() -> Result<()> {
    use std::{os::unix::process::ExitStatusExt, process::Stdio};
    for point in ["during_second_file", "before_commit", "after_commit", "after_pointer"] {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let log = std::fs::File::create(root.join("child.log"))?;
        let mut child = tokio::process::Command::new(std::env::current_exe()?)
            .args(["--ignored", "--exact", "p114_native_file_crash_child", "--nocapture"])
            .env("CHAINWORKS_P114_CRASH_PROOF_DIRECTORY", &root)
            .env("CHAINWORKS_P114_CRASH_PROOF_POINT", point).env("RUST_MIN_STACK", "8388608")
            .stdout(Stdio::from(log.try_clone()?)).stderr(Stdio::from(log)).kill_on_drop(true).spawn()?;
        let marker = root.join("checkpoint.json");
        tokio::time::timeout(Duration::from_secs(45), async {
            while !marker.exists() {
                if let Some(status) = child.try_wait()? {
                    anyhow::bail!("native {point} child exited {status}: {}", std::fs::read_to_string(root.join("child.log"))?);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<(), anyhow::Error>(())
        }).await.with_context(||format!("native child missed {point}"))??;
        child.start_kill()?;
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), child.wait()).await??.signal(), Some(libc::SIGKILL));
        let setup: Value = serde_json::from_slice(&std::fs::read(root.join("setup.json"))?)?;
        let database_url = setup["database_url"].as_str().unwrap().to_owned();
        let reopened = pool(&database_url).await?;
        let run: RunId = setup["run_id"].as_str().unwrap().parse()?;
        let stage: StageExecutionId = setup["stage_execution_id"].as_str().unwrap().parse()?;
        let expected: BTreeMap<String, String> = serde_json::from_value(setup["expected_outputs"].clone())?;
        if point == "during_second_file" {
            let checkpoint: Value = serde_json::from_slice(&std::fs::read(&marker)?)?;
            let private: Vec<PathBuf> = serde_json::from_value(checkpoint["private_paths"].clone())?;
            assert_eq!(private.len(), 3);
            let path_for = |name: &str| private.iter().find(|path| path.file_name().unwrap() == name).unwrap();
            assert_eq!(std::fs::read(path_for("proposal_current"))?, expected["proposal_current"].as_bytes());
            assert_eq!(std::fs::read(path_for("proposal_revision_summary"))?.len(), expected["proposal_revision_summary"].len()/2);
            assert!(std::fs::read(path_for("proposal_feedback_coverage"))?.is_empty());
        }
        let pre_commit = matches!(point, "during_second_file" | "before_commit");
        assert_eq!(outputs::current_generation(&reopened, run).await?, if pre_commit {1} else {2});
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as("SELECT generation,published_at FROM p114_native_file_bundles WHERE run_id=$1")
            .bind(run.to_string()).fetch_all(&reopened).await?;
        if pre_commit {
            assert!(rows.is_empty());
            if point == "before_commit" {
                let stored = db::repos::runs::find_by_id(&reopened, run).await?.unwrap();
                let catalog = engine::workflow_bundle::runtime_export_root(&stored)?
                    .join(format!("evidence/runs/{run}/native-workflow-bundles"));
                let catalogs: Vec<_> = std::fs::read_dir(catalog)?.filter_map(|entry|entry.ok())
                    .filter(|entry|entry.path().join("manifest.json").is_file()).collect();
                assert_eq!(catalogs.len(), 1, "complete immutable catalog exists before SQLite acceptance");
                let manifest: Value = serde_json::from_slice(&std::fs::read(catalogs[0].path().join("manifest.json"))?)?;
                for (name, body) in &expected {
                    assert_eq!(std::fs::read(catalogs[0].path().join(name))?, body.as_bytes());
                    assert_eq!(manifest["hashes"][name], db::evidence_spool::sha256_hex(body.as_bytes()));
                }
            }
        } else {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].1.is_some(), point == "after_pointer");
            if point == "after_commit" {
                assert!(engine::workflow_bundle::pin_runtime_at(&reopened, run, 2).await.is_err(),
                    "new reader holds between SQLite acceptance and pointer publication");
            }
        }
        let stored = db::repos::runs::find_by_id(&reopened, run).await?.unwrap();
        let plan = engine::command_handler::compile_run_plan_from_snapshot(&stored)?.unwrap();
        let adapter = Arc::new(WriterAdapter::new(reopened.clone(), "fixture", expected.clone(), false));
        *adapter.call_log.lock().unwrap() = Some(root.join("provider-calls.jsonl"));
        let (queue, executor) = Harness::runtime(reopened.clone(), adapter.clone());
        let mut h = Harness { _directory:None,database_url,pool:reopened,run,stage,state:REFINE,
            task:plan.states[REFINE].tasks[0].clone(),invoke_id:setup["invoke_id"].as_str().unwrap().to_owned(),
            queue,executor,adapter };
        h.recover_and_invoke().await?;
        h.accepted_reply(&expected, 2).await?;
        let pinned = engine::workflow_bundle::pin_runtime_at(&h.pool, run, 2).await?.unwrap();
        for (name, body) in expected { assert_eq!(pinned.read(&name)?, body); }
        assert_eq!(h.adapter.calls.load(Ordering::SeqCst), usize::from(point == "during_second_file"));
        assert_eq!(std::fs::read_to_string(root.join("provider-calls.jsonl"))?.lines().count(), 2);
        let completed: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
            .bind(&h.invoke_id).fetch_one(&h.pool).await?;
        assert_eq!(completed, "completed");
        let advances: i64 = sqlx::query_scalar("SELECT count(*) FROM work_items WHERE id=$1")
            .bind(format!("advance-after-invoke:{}", h.invoke_id)).fetch_one(&h.pool).await?;
        assert_eq!(advances, 1);
        assert_eq!(db::repos::p114_rollout::metrics(&h.pool, Some(run)).await?.p114_bundle_publications_total, 1);
        println!("P114 native owned SIGKILL {point}: complete generation=2, one publication and advance");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "owned subprocess helper; requires CHAINWORKS_P114_CRASH_DIRECTORY"]
async fn p114_executor_crash_child() -> Result<()> {
    let parent = PathBuf::from(std::env::var("CHAINWORKS_P114_CRASH_DIRECTORY")?);
    let directory = tempfile::Builder::new()
        .prefix("executor-child-")
        .tempdir_in(&parent)?;
    let after_accept = std::env::var_os("CHAINWORKS_P114_POST_ACCEPT").is_some();
    let h = Harness::new_with_directory(directory, REFINE, "fixture", 9, !after_accept, 1, true).await?;
    *h.adapter.call_log.lock().unwrap() = Some(parent.join("provider-calls.jsonl"));
    if after_accept {
        let expected = h.configure_notes_repair(0)?;
        h.invoke().await?;
        h.accepted_reply(&expected, 2).await?;
        crate::parity_control::write_atomic_json(&parent.join("accepted.json"), &json!({
            "database_url":h.database_url,"run_id":h.run,"stage_execution_id":h.stage,
            "invoke_id":h.invoke_id,"expected_outputs":expected,
        }))?;
        std::fs::File::open(&parent)?.sync_all()?;
        std::future::pending::<()>().await;
    }
    *h.adapter.crash_marker.lock().unwrap() = Some((
        parent.join("root-staged.json"),
        json!({
            "database_url":h.database_url,"run_id":h.run,"stage_execution_id":h.stage,
            "invoke_id":h.invoke_id,"expected_outputs":h.expected()
        }),
    ));
    Box::pin(h.executor.process_next_item()).await?;
    anyhow::bail!("staging child returned before its parent killed the process")
}

#[cfg(unix)]
#[tokio::test]
async fn sigkill_after_repaired_acceptance_preserves_completed_work_and_single_advance() -> Result<()> {
    use std::{os::unix::process::ExitStatusExt, process::Stdio};
    let directory = tempfile::tempdir()?;
    let root = directory.path().canonicalize()?;
    let log = std::fs::File::create(root.join("child.log"))?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .args(["--ignored", "--exact", "p114_executor_crash_child", "--nocapture"])
        .env("CHAINWORKS_P114_CRASH_DIRECTORY", &root)
        .env("CHAINWORKS_P114_POST_ACCEPT", "1").env("RUST_MIN_STACK", "8388608")
        .stdout(Stdio::from(log.try_clone()?)).stderr(Stdio::from(log)).kill_on_drop(true).spawn()?;
    let marker = root.join("accepted.json");
    tokio::time::timeout(Duration::from_secs(45), async {
        while !marker.exists() {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("acceptance child exited {status}: {}", std::fs::read_to_string(root.join("child.log"))?);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok::<(), anyhow::Error>(())
    }).await.context("acceptance child did not reach its durable checkpoint")??;
    child.start_kill()?;
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), child.wait()).await??.signal(), Some(libc::SIGKILL));
    let marker: Value = serde_json::from_slice(&std::fs::read(marker)?)?;
    let reopened = pool(marker["database_url"].as_str().unwrap()).await?;
    let run: RunId = marker["run_id"].as_str().unwrap().parse()?;
    let expected: BTreeMap<String, String> = serde_json::from_value(marker["expected_outputs"].clone())?;
    let adapter = Arc::new(WriterAdapter::new(reopened.clone(), "fixture", expected.clone(), false));
    let (queue, _) = Harness::runtime(reopened.clone(), adapter.clone());
    let recovery = RecoveryService::new(reopened.clone(), queue, event_bus::new_bus(64));
    Box::pin(recovery.run_startup_repair_and_drain()).await?;
    assert_eq!(outputs::current_generation(&reopened, run).await?, 2);
    for (name, body) in expected {
        let accepted = outputs::read_at(&reopened, run, &name, 2).await?.unwrap();
        assert_eq!(accepted.content, body);
        assert_eq!(accepted.sha256, db::evidence_spool::sha256_hex(body.as_bytes()));
    }
    let invoke = marker["invoke_id"].as_str().unwrap();
    let state: String = sqlx::query_scalar("SELECT status FROM work_items WHERE id=$1")
        .bind(invoke).fetch_one(&reopened).await?;
    assert_eq!(state, "completed");
    let advances: i64 = sqlx::query_scalar("SELECT count(*) FROM work_items WHERE id=$1")
        .bind(format!("advance-after-invoke:{invoke}")).fetch_one(&reopened).await?;
    assert_eq!(advances, 1);
    let executions: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id WHERE s.run_id=$1")
        .bind(run.to_string()).fetch_one(&reopened).await?;
    assert_eq!(executions, 1);
    assert_eq!(adapter.calls.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read_to_string(root.join("provider-calls.jsonl"))?.lines().count(), 2);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn sigkill_of_executor_test_process_preserves_root_and_avoids_second_author_call(
) -> Result<()> {
    use std::{os::unix::process::ExitStatusExt, process::Stdio};
    let directory = tempfile::tempdir()?;
    let root = directory.path().canonicalize()?;
    let log = std::fs::File::create(root.join("child.log"))?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "p114_executor_crash_child",
            "--nocapture",
        ])
        .env("CHAINWORKS_P114_CRASH_DIRECTORY", &root)
        .env("RUST_MIN_STACK", "8388608")
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .kill_on_drop(true)
        .spawn()?;
    let marker = root.join("root-staged.json");
    tokio::time::timeout(Duration::from_secs(45), async {
        while !marker.exists() {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!(
                    "staging child exited {status}: {}",
                    std::fs::read_to_string(root.join("child.log"))?
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("staging child did not persist its root before timeout")??;
    child.start_kill()?;
    let killed = tokio::time::timeout(Duration::from_secs(5), child.wait()).await??;
    assert_eq!(
        killed.signal(),
        Some(libc::SIGKILL),
        "kill only the child spawned by this test"
    );
    let marker: Value = serde_json::from_slice(&std::fs::read(marker)?)?;
    let database_url = marker["database_url"].as_str().unwrap().to_owned();
    let reopened = pool(&database_url).await?;
    let run: RunId = marker["run_id"].as_str().unwrap().parse()?;
    let stage: StageExecutionId = marker["stage_execution_id"].as_str().unwrap().parse()?;
    let stored = db::repos::runs::find_by_id(&reopened, run)
        .await?
        .context("child run disappeared")?;
    let plan = engine::command_handler::compile_run_plan_from_snapshot(&stored)?
        .context("child frozen plan disappeared")?;
    let expected: BTreeMap<String, String> =
        serde_json::from_value(marker["expected_outputs"].clone())?;
    let adapter = Arc::new(WriterAdapter::new(
        reopened.clone(),
        "fixture",
        expected.clone(),
        false,
    ));
    *adapter.call_log.lock().unwrap() = Some(root.join("provider-calls.jsonl"));
    let (queue, executor) = Harness::runtime(reopened.clone(), adapter.clone());
    let mut h = Harness {
        _directory: None,
        database_url,
        pool: reopened,
        run,
        stage,
        state: REFINE,
        task: plan.states[REFINE].tasks[0].clone(),
        invoke_id: marker["invoke_id"].as_str().unwrap().to_owned(),
        queue,
        executor,
        adapter,
    };
    h.recover_and_invoke().await?;
    h.accepted_reply(&expected, 2).await?;
    assert_eq!(
        h.adapter.calls.load(Ordering::SeqCst),
        0,
        "recovery must not dispatch another writer"
    );
    let calls = std::fs::read_to_string(root.join("provider-calls.jsonl"))?;
    assert_eq!(
        calls.lines().count(),
        1,
        "one durable call across both OS processes"
    );
    let attempts = agent_executions::find_by_stage(&h.pool, h.stage).await?;
    assert_eq!(attempts.len(), 2);
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt.status == AgentStatus::Cancelled)
            .count(),
        1
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt.status == AgentStatus::Completed)
            .count(),
        1
    );
    let sources:Vec<String>=sqlx::query_scalar("SELECT source_agent_execution_id FROM workflow_proposal_draft_revisions WHERE run_id=$1 AND parent_revision_id IS NULL")
        .bind(h.run.to_string()).fetch_all(&h.pool).await?;
    assert_eq!(
        sources,
        [marker["source_agent_execution_id"]
            .as_str()
            .unwrap()
            .to_owned()]
    );
    let accepted = outputs::read_at(&h.pool, h.run, OUTPUTS[0], 2)
        .await?
        .unwrap();
    assert_ne!(
        accepted.agent_execution_id.as_deref(),
        marker["source_agent_execution_id"].as_str(),
        "original and settling attempts must remain distinct"
    );
    Ok(())
}

#[path = "support/p114_matched_native.rs"]
mod p114_matched_native;

#[path = "support/p114_transport_cost.rs"]
mod p114_transport_cost;

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}

#[path = "support/parity_control_bridge.rs"]
mod parity_control;
