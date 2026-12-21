//! Frozen-v1 run resume through compiler -> orchestrator -> BackgroundExecutor.
//! Enrollment during source-recovery tests uses the preceding real writer shadow.
use acp::{ExecutionRequest, ExecutionResult};
use anyhow::{Context, Result};
use async_trait::async_trait;
use db::repos::{ideas, runs, stages, work_items, workflow_outputs};
use domain::{
    idea::{Idea, IdeaStatus},
    ids::{IdeaId, RunId},
    run::RunStatus,
};
use engine::{executor::BackgroundExecutor, orchestrator::Orchestrator, work_queue::WorkQueue};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct FlowState {
    reject_first_writer: bool,
    writer_execution_ids: Vec<String>,
    normalizer_calls: usize,
    aggregates: usize,
    refinements: Vec<Vec<String>>,
    decomposition_calls: usize,
    review_calls: usize,
    origin_a: Option<Value>,
    verified_a_observed: bool,
    repaired_aggregate: Option<(String, i64, Value)>,
    retained_assignment_observed: bool,
}
struct Provider {
    state: Arc<Mutex<FlowState>>,
    pool: sqlx::PgPool,
    repair_aggregate: bool,
}

/// A system-owned test release proof from the preceding real writer shadow.
async fn open_enrollment(pool: &sqlx::PgPool, run: RunId, stage: &str) -> Result<()> {
    use db::repos::review_context_admission as admission;
    let state = admission::readback(pool).await?;
    let shadow = admission::read_shadow(
        pool,
        state
            .latest_shadow_id
            .as_deref()
            .context("missing accepted writer shadow")?,
    )
    .await?
    .unwrap();
    let proof = admission::AdmissionReleaseProof {
        schema_version: "p113_review_context_admission_v1".into(),
        build_identity: admission::executing_build_identity()?.into(),
        contract_version: admission::CONTRACT_VERSION,
        cutover_policy_revision: admission::CUTOVER_POLICY_REVISION.into(),
        gate: "review-context".into(),
        gate_passed: true,
        shadow_id: shadow.shadow_id,
        shadow_sha256: shadow.shadow_sha256,
        admission_revision: shadow.admission_revision,
        status: "pass".into(),
        decision: "release".into(),
    };
    let name = "review_context_admission_proof";
    let generation = workflow_outputs::commit(
        pool,
        &workflow_outputs::CommitOutputs {
            run_id: run,
            stage_execution_id: stage,
            agent_execution_id: None,
            expected_generation: workflow_outputs::current_generation(pool, run).await?,
            idempotency_key: "preceding-writer-shadow-proof",
            inputs: &[],
            outputs: &std::collections::BTreeMap::from([(
                name.into(),
                serde_json::to_string(&proof)?,
            )]),
        },
    )
    .await?;
    let output = workflow_outputs::read_at(pool, run, name, generation)
        .await?
        .unwrap();
    let reference = domain::review_context::SourceReference {
        run_id: run,
        name: name.into(),
        producing_generation: generation,
        source_sha256: output.sha256,
    };
    admission::enable_admission(pool, shadow.admission_revision, &reference).await?;
    admission::check_admission(pool, Some(1)).await?;
    Ok(())
}

async fn assert_new_enrollment_closed(pool: &sqlx::PgPool, active: RunId) -> Result<()> {
    use domain::commands::{CallerContext, Command, StartRunCmd};
    let prior = runs::find_by_id(pool, active).await?.unwrap();
    let mut idea = ideas::find_by_id(pool, prior.idea_id).await?.unwrap();
    idea.id = IdeaId::new();
    ideas::insert(pool, &idea).await?;
    let workspace = tempfile::tempdir()?;
    // A real new enrollment compiles the complete workflow, its catalog policy
    // and passes delivery preflight before checking the transaction's admission.
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../examples");
    let fixture = tempfile::tempdir()?;
    let workflow_path = fixture.path().join("workflow.yaml");
    let workflow = std::fs::read_to_string(examples.join("workflows/full-mvp-live.yaml"))?;
    std::fs::write(&workflow_path, workflow.replacen("workflow:\n", "workflow:\n  review_context_contract_version: v1\n", 1))?;
    let repo = fixture.path().join("repo");
    let worktrees = fixture.path().join("worktrees");
    std::fs::create_dir(&repo)?;
    std::fs::create_dir(&worktrees)?;
    for args in [
        vec!["init", "--initial-branch", "main"],
        vec!["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "--allow-empty", "-m", "Fixture base"],
    ] {
        let result = std::process::Command::new("git").current_dir(&repo).args(args).output()?;
        anyhow::ensure!(result.status.success(), "temporary delivery repository: {}", String::from_utf8_lossy(&result.stderr));
    }
    // Keep the full workflow's Connect preflight valid. Closed enrollment must
    // stop before any release execution or connection to this owned endpoint.
    let receiver = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    receiver.set_nonblocking(true)?;
    let release_target = format!("http://{}/receive", receiver.local_addr()?);
    let command = Command::StartRun(StartRunCmd {
        idea_id: idea.id,
        workflow_id: prior.workflow_id,
        workflow_title: prior.workflow_title,
        workspace_root: workspace.path().display().to_string(),
        artifact_root: workspace.path().join("artifacts").display().to_string(),
        workflow_yaml_path: workflow_path.display().to_string(),
        agent_catalog_yaml_path: examples.join("agents/agents.yaml").display().to_string(),
        delivery_configuration_json: Some(json!({
            "repo_identifier":"source-repair-check","repo_root":repo,"base_branch":"main",
            "worktree_base_path":worktrees,"target_branch":"cw/source-repair",
            "release_mode":"sandbox","release_target_id":release_target
        }).to_string()),
        review_routing_json: None,
        rollout_contract_preflight_policy_json: None,
        closeout_readiness_mode: None,
    });
    let handler = engine::command_handler::CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    let error = match handler.handle(command, CallerContext::test_fixture()).await {
        Err(error) => error,
        Ok(result) => match result.result {
            engine::command_handler::CommandResult::StartRunBlockedByDeliveryPreflight(blocked) => {
                anyhow::bail!("enrollment fixture stopped before admission: {}",
                    serde_json::to_string(&blocked.delivery_preflight)?)
            }
            engine::command_handler::CommandResult::RunStarted { run_id } => {
                anyhow::bail!("StartRun {run_id} accepted after source repair")
            }
            _ => anyhow::bail!("unexpected StartRun outcome after source repair"),
        },
    };
    assert!(
        matches!(
            error.downcast_ref(),
            Some(db::repos::review_context_admission::AdmissionError::Closed)
        ),
        "{error:#}"
    );
    assert!(matches!(receiver.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
    assert_eq!(std::fs::read_dir(workspace.path())?.count(), 0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM runs WHERE idea_id=$1")
        .bind(idea.id.to_string())
        .fetch_one(pool)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[async_trait]
impl acp::adapters::AcpAdapter for Provider {
    fn provider_name(&self) -> &str {
        "claude"
    }
    async fn execute(&self, req: ExecutionRequest) -> Result<ExecutionResult> {
        let task = req
            .prompt
            .lines()
            .find_map(|line| line.strip_prefix("## Task: "))
            .context("fixture missing actual task directive")?;
        let inputs = req
            .input_manifest
            .as_ref()
            .and_then(|manifest| manifest.workflow_records())
            .unwrap_or_default();
        let input = |name: &str| -> Result<&acp::input_context::WorkflowInput> {
            inputs
                .iter()
                .find(|value| value.name == name)
                .with_context(|| format!("fixture missing delivered {name}"))
        };
        let repair = self.repair_aggregate
            && task == "aggregate_proposal_reviews"
            && self.state.lock().unwrap().aggregates == 1;
        if repair {
            let corpus = input("review_corpus_bundle_v2")?;
            let manifest: Value = serde_json::from_str(&corpus.content)?;
            let stage = manifest["review_pass_id"].as_str().unwrap();
            open_enrollment(&self.pool, req.run_id, stage)
                .await
                .expect("enable real admission before fault");
            // Simulate storage loss after provider release, including a projection
            // referenced by already accepted decision-fragment locators. A separate
            // disposable fault connection leaves live runtime connections untouched.
            let source = manifest["selected_review_versions"][0].clone();
            lose_version(&self.pool, req.run_id, &source).await?;
            self.state.lock().unwrap().repaired_aggregate =
                Some((stage.into(), corpus.generation, source));
        }
        let mut state = self.state.lock().unwrap();
        let mut outputs = std::collections::BTreeMap::<String, String>::new();
        if task == "normalize_idea_and_open_run" {
            state.normalizer_calls += 1;
            outputs.insert(
                "idea_brief".into(),
                json!({"goal":"Review integration"}).to_string(),
            );
            outputs.insert(
                "orchestrator_summary".into(),
                json!({"summary":"Normalize accepted idea"}).to_string(),
            );
            outputs.insert(
                "run_state".into(),
                json!({"context":"Idea normalized"}).to_string(),
            );
        } else if task == "draft_initial_proposal" {
            input("idea_brief")?;
            input("run_state")?;
            outputs.insert(
                "proposal_current".into(),
                json!({"revision":1,"summary":"Full editable proposal","rollout_contract_v1":{"schema_version":"rollout_contract_v1","applicability":"not_applicable","not_applicable_justification":"Synthetic review fixture without release side effects."}}).to_string(),
            );
            outputs.insert(
                "proposal_revision_summary".into(),
                json!({"summary":"Initial editable proposal"}).to_string(),
            );
        } else if task.starts_with("dynamic_review_") {
            state.review_calls += 1;
            let name = format!(
                "proposal_review_{}",
                req.agent_id
                    .strip_prefix("proposal_reviewer_")
                    .unwrap_or(&req.agent_id)
            );
            let mut review = json!({"agent_id":req.agent_id,"role":"reviewer","score":8.0,"decision":"changes_required","verdict":"changes_required",
                "summary":"Check a concrete criterion","issues":if state.aggregates<=1 {json!([{"issue_id":if state.aggregates==0 {"same-local-id".into()}else{format!("{}-r{}-issue",req.agent_id,state.aggregates + 1)},"finding":req.agent_id}])} else {json!([])},"blocking_issues":[],"non_blocking_issues":[],"suggestions":[],"assumptions":[]});
            if state.aggregates > 0 {
                let assignment: Value = serde_json::from_str(
                    req.prompt
                        .lines()
                        .find_map(|line| line.strip_prefix("P113 independent review assignment: "))
                        .context("reviewer assignment directive missing")?,
                )?;
                if state.aggregates == 1 {
                    let mut origin = assignment["items"]
                        .as_array()
                        .context("missing assignment items")?
                        .first()
                        .context("R2 missing original item A")?
                        .clone();
                    if origin["source_review_pass_id"].is_null() {
                        origin["source_review_pass_id"] =
                            assignment["source_review_pass_id"].clone();
                    }
                    if let Some(prior) = &state.origin_a {
                        assert_eq!(prior, &origin);
                    } else {
                        state.origin_a = Some(origin);
                    }
                }
                let origin = state
                    .origin_a
                    .clone()
                    .context("original item A was never assigned")?;
                if state.aggregates == 2 {
                    let retained = assignment["items"]
                        .as_array()
                        .context("missing R3 assignment items")?
                        .iter()
                        .any(|item| {
                            item["source_review_pass_id"] == origin["source_review_pass_id"]
                                && item["item_id"] == origin["item_id"]
                                && item["item_revision"] == origin["item_revision"]
                        });
                    anyhow::ensure!(retained,"R3 reviewer assignment omitted original item A after aggregation continued only mutable");
                    state.retained_assignment_observed = true;
                }
                let proposal = input("proposal_current")?;
                let reviewed = json!({"run_id":req.run_id,"name":proposal.name,"producing_generation":proposal.generation,"source_sha256":proposal.sha256});
                let results:Vec<_>=origin["required_criterion_ids"].as_array().context("original criterion IDs missing")?.iter().map(|criterion|json!({"criterion_id":criterion,
                    "status":if state.aggregates==1 {"verified"}else{"open"},"basis":"Independently checked on the current accepted proposal",
                    "evidence":[{"source":reviewed,"selector":{"type":"bytes","start":0,"end":1}}]})).collect();
                let decision = json!({"schema_version":1,"run_id":req.run_id,"source_review_pass_id":origin["source_review_pass_id"],"item_id":origin["item_id"],"item_revision":origin["item_revision"],
                    "reviewed_proposal":reviewed,"issuer":{"type":"reviewer","agent_execution_id":req.agent_execution_id},"review_pass_id":req.stage_execution_id,
                    "decision_id":format!("{}:retained-A",req.agent_execution_id.unwrap()),"expected_previous_decision_id":null,"criterion_results":results});
                // Repeat the same delivery in R3; the second acceptance must add
                // no decision, event, or reopen.
                review["review_item_decisions"] = if state.aggregates == 2 {
                    json!([decision.clone(), decision])
                } else {
                    let mut decisions = vec![decision.clone()];
                    for id in ["mutable", "open-sibling"] {
                        let item = assignment["items"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|item| item["item_id"] == id)
                            .unwrap();
                        let mut other = decision.clone();
                        other["item_id"] = json!(id);
                        other["decision_id"] =
                            json!(format!("{}:{id}", req.agent_execution_id.unwrap()));
                        for (result, criterion) in other["criterion_results"]
                            .as_array_mut()
                            .unwrap()
                            .iter_mut()
                            .zip(item["required_criterion_ids"].as_array().unwrap())
                        {
                            result["criterion_id"] = criterion.clone();
                            result["status"] = json!("open");
                        }
                        decisions.push(other);
                    }
                    json!(decisions)
                };
            }
            outputs.insert(name, review.to_string());
        } else if task == "aggregate_proposal_reviews" {
            let corpus = input("review_corpus_bundle_v2")?;
            let body: Value = serde_json::from_str(&corpus.content)?;
            let reference = json!({"run_id":req.run_id,"review_pass_id":body["review_pass_id"],"stage_execution_id":body["stage_execution_id"],
                "attempt_number":body["attempt_number"],"producing_generation":corpus.generation,"source_sha256":corpus.sha256});
            let ids: Vec<Value> = body["source_issues"]
                .as_array()
                .context("missing delivered source inventory")?
                .iter()
                .map(|issue| if state.aggregates==0 { json!({"issue_id":issue["issue_id"],"source":issue["source"]}) } else {issue["issue_id"].clone()})
                .collect();
            let score = if state.aggregates == 0 { 8.0 } else { 8.5 };
            state.aggregates += 1;
            outputs.insert("proposal_review_summary".into(),json!({"review_pass_id":body["review_pass_id"],"review_corpus_ref":reference,
                "pass":true,"average_score":score,"aggregate_score":score,"min_individual_score":8.0,"blocker_count":0,
                "blocking_issues":[],"summary":"Actual review aggregate","blocking_required_changes":[],"advisory_follow_ups":[],"recurring_themes":[],"decision":"refine"}).to_string());
            outputs.insert("score_lift_backlog".into(),json!({"review_pass_id":body["review_pass_id"],"review_corpus_ref":reference,"source_proposal_artifact":"proposal_current",
                "items":match state.aggregates {
                    1 => json!(["merged", "mutable", "open-sibling"].map(|id| json!({"id":id,"item_revision":1,"source_issue_ids":ids,"summary":id,"required":id!="merged","owner_class":"proposal_writer","status":"open","status_basis":"Selected reviewers identified the finding"}))),
                    2 => json!([{"id":"mutable","source_review_pass_id":state.origin_a.as_ref().unwrap()["source_review_pass_id"],"item_revision":2,"previous_item_revision":1,"source_issue_ids":ids,"required":true,"owner_class":"proposal_writer","status":"open","status_basis":"Revision two retains the finding"}]),
                    _ => json!([])
                }}).to_string());
            outputs.insert(
                "reviewer_scope_plan".into(),
                json!({"scope":"Selected source criteria"}).to_string(),
            );
            outputs.insert(
                "proposal_fact_digest".into(),
                json!({"summary":"Frozen facts"}).to_string(),
            );
            outputs.insert(
                "run_state".into(),
                json!({"context":"Accepted review"}).to_string(),
            );
        } else if task == "refine_proposal" {
            let names = inputs
                .iter()
                .map(|input| input.name.clone())
                .collect::<Vec<_>>();
            for name in [
                "idea_brief",
                "proposal_current",
                "proposal_review_summary",
                "review_corpus_bundle_v2",
                "score_lift_backlog",
                "proposal_fact_digest",
                "run_state",
            ] {
                input(name)?;
            }
            assert_eq!(
                names.len(),
                if state.refinements.is_empty() { 7 } else { 8 }
            );
            if !state.refinements.is_empty() {
                assert!(input("proposal_decomposition_plan")?
                    .content
                    .contains("Reason appears only in split plan"));
            }
            state
                .writer_execution_ids
                .push(req.agent_execution_id.unwrap().to_string());
            state.refinements.push(names);
            let backlog: Value = serde_json::from_str(&input("score_lift_backlog")?.content)?;
            let addressed: Vec<_> = backlog["items"]
                .as_array()
                .context("writer backlog missing")?
                .iter()
                .map(|item| item["id"].clone())
                .collect();
            outputs.insert(
                "proposal_current".into(),
                json!({"revision":state.refinements.len()+1,"summary":"Full refined proposal","rollout_contract_v1":{"schema_version":"rollout_contract_v1","applicability":"not_applicable","not_applicable_justification":"Synthetic review fixture without release side effects."}})
                    .to_string(),
            );
            outputs.insert(
                "proposal_revision_summary".into(),
                json!({"summary":"Changed criterion","addressed_issue_ids":addressed}).to_string(),
            );
            outputs.insert("proposal_feedback_coverage".into(),json!({"proposal_revision_id":state.refinements.len()+1,"source_review_pass_id":backlog["review_pass_id"],
                "backlog_items_addressed":addressed,"backlog_items_unresolved":[],"backlog_items_deferred":[],"backlog_items_disputed":[],"sections_changed":["summary"]}).to_string());
        } else if task == "decompose_proposal_before_implementation" {
            state.decomposition_calls += 1;
            let split = state.decomposition_calls == 1;
            outputs.insert("proposal_decomposition_plan".into(),json!({"schema_version":"proposal_decomposition_plan_v1","requires_split":split,
                "implementation_start_decision":if split{"split_required"}else{"ready_with_declared_boundaries"},
                "split_candidates":if split{json!([{"candidate_id":"child-1","reason":"Reason appears only in split plan"}])}else{json!([])}}).to_string());
        } else {
            anyhow::bail!("unexpected provider task {task}");
        }
        let mut result = ExecutionResult::from_durable_submission(
            req.agent_execution_id
                .context("missing real execution id")?,
        );
        if task == "refine_proposal" {
            let first = state.writer_execution_ids.len() == 1;
            result.usage = Some(acp::UsageSnapshot {
                input_tokens: Some(if first { 51 } else { 23 }),
                output_tokens: Some(if first { 13 } else { 7 }),
                cached_input_tokens: Some(if first { 17 } else { 5 }),
                ..Default::default()
            });
            if first && state.reject_first_writer {
                outputs.clear();
                state.refinements.clear();
            }
        }
        result.session_generation_id = req.session_generation_id;
        result.discovered_artifacts = outputs
            .into_iter()
            .map(|(name, body)| acp::DiscoveredArtifact {
                name,
                content: body.into_bytes(),
                source_path: None,
                source_kind: acp::DiscoveredArtifactSourceKind::ProviderEnvelope,
            })
            .collect();
        Ok(result)
    }
}

fn fixture_files(dir: &std::path::Path, transport: &str) -> Result<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut workflow: serde_yaml::Value = serde_yaml::from_slice(&std::fs::read(
        root.join("examples/workflows/full-mvp-live.yaml"),
    )?)?;
    workflow["workflow"]["review_context_contract_version"] = "v1".into();
    workflow["workflow"]["execution"]["artifact_transport"] = transport.into();
    workflow["states"]
        .as_mapping_mut()
        .unwrap()
        .retain(|name, _| {
            matches!(
                name.as_str(),
                Some(
                    "state_1_idea_received"
                        | "state_2_proposal_drafted"
                        | "state_4_proposal_reviewed"
                        | "state_5_proposal_refined"
                        | "state_5a_proposal_decomposition_reviewed"
                )
            )
        });
    workflow["states"]["state_2_proposal_drafted"]["transitions"] =
        serde_yaml::from_str("[{to: state_4_proposal_reviewed, when: 'true'}]")?;
    workflow["states"]["state_4_proposal_reviewed"]["run"]["then"][0]["outputs"] =
        serde_yaml::from_str(
            "[proposal_review_summary,score_lift_backlog,proposal_fact_digest,reviewer_scope_plan,run_state]",
        )?;
    workflow["states"]["state_5a_proposal_decomposition_reviewed"]["transitions"][1]["to"] =
        "done".into();
    workflow["states"]["done"] =
        serde_yaml::from_str("{label: Done, type: end, owner: lead_orchestrator}")?;
    let mut catalog: serde_yaml::Value =
        serde_yaml::from_slice(&std::fs::read(root.join("examples/agents/agents.yaml"))?)?;
    catalog
        .as_mapping_mut()
        .unwrap()
        .remove(serde_yaml::Value::from("skills"));
    catalog
        .as_mapping_mut()
        .unwrap()
        .remove(serde_yaml::Value::from("escalation_policies"));
    for agent in catalog["agents"].as_sequence_mut().unwrap() {
        let agent = agent.as_mapping_mut().unwrap();
        for field in [
            "skill_ref",
            "skill_role",
            "worktree_policy",
            "session_reuse_scope",
            "session_family_id",
            "mcp",
        ] {
            agent.remove(serde_yaml::Value::from(field));
        }
    }
    for profile in catalog["backend_profiles"]
        .as_mapping_mut()
        .unwrap()
        .values_mut()
    {
        let profile = profile.as_mapping_mut().unwrap();
        profile.insert("provider".into(), "claude_acp".into());
        for field in ["model", "mcp", "effort", "toolchain_cache_policy"] {
            profile.remove(serde_yaml::Value::from(field));
        }
    }
    for contract in catalog["contracts"].as_mapping_mut().unwrap().values_mut() {
        *contract=serde_yaml::from_str("{format: json, machine_format: json, validation_mode: strict_structured, required_fields: []}")?;
    }
    let wf = dir.join("workflow.yaml");
    let cat = dir.join("agents.yaml");
    std::fs::write(&wf, serde_yaml::to_string(&workflow)?)?;
    std::fs::write(&cat, serde_yaml::to_string(&catalog)?)?;
    Ok((wf.display().to_string(), cat.display().to_string()))
}

struct FrozenRun {
    pool: sqlx::PgPool,
    database_url: String,
    run_id: RunId,
    _dir: tempfile::TempDir,
}

async fn frozen_run(transport: &str, archive_replay: bool) -> Result<FrozenRun> {
    let dir = tempfile::tempdir()?;
    let database_url = format!(
        "{}",
        dir.path().join("review.sqlite").display()
    );
    let pool = crate::pg_fixture::open(&database_url).await?;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await?;
    let (workflow_path, catalog_path) = fixture_files(dir.path(), transport)?;
    if archive_replay {
        let mut workflow: serde_yaml::Value =
            serde_yaml::from_slice(&std::fs::read(&workflow_path)?)?;
        workflow["states"]["state_4_proposal_reviewed"]["transitions"][1]["to"] = "done".into();
        std::fs::write(&workflow_path, serde_yaml::to_string(&workflow)?)?;
    }
    let compiled = workflow::compiler::compile(&workflow_path, &catalog_path)?;
    assert_eq!(
        compiled.review_context_contract_version.as_deref(),
        Some("v1")
    );
    let idea_id = IdeaId::new();
    ideas::insert(
        &pool,
        &Idea {
            id: idea_id,
            title: "Review handoff".into(),
            body: "Exercise exact review context".into(),
            workspace_root_path: None,
            project_key: None,
            status: IdeaStatus::Active,
            created_at: chrono::Utc::now(),
            archived_at: None,
        },
    )
    .await?;
    // The fixture starts from a frozen run while new enrollment is closed.
    let run_id = RunId::new();
    let artifact_root = dir.path().join("artifacts");
    let meta_root = dir
        .path()
        .join(".chainworks")
        .join("runs")
        .join(run_id.to_string());
    std::fs::create_dir_all(&artifact_root)?;
    std::fs::create_dir_all(&meta_root)?;
    let run: domain::run::Run = serde_json::from_value(json!({
        "id":run_id,"idea_id":idea_id,"status":"running","workflow_id":"review-context-fixture","workflow_title":"Review context fixture",
        "workspace_root":dir.path().display().to_string(),"artifact_root":artifact_root.display().to_string(),"started_at":chrono::Utc::now(),
        "current_state":compiled.initial_state,"workflow_yaml_path":workflow_path,"agent_catalog_yaml_path":catalog_path,
        "workflow_snapshot_json":compiled.workflow_snapshot_json,"catalog_snapshot_json":compiled.catalog_snapshot_json,
        "workflow_snapshot_hash":compiled.workflow_snapshot_hash,"catalog_snapshot_hash":compiled.catalog_snapshot_hash,
        "chainworks_meta_root":meta_root.display().to_string()
    }))?;
    runs::insert(&pool, &run).await?;
    Ok(FrozenRun {
        pool,
        run_id,
        database_url,
        _dir: dir,
    })
}

async fn full_flow(transport: &str) -> Result<()> {
    full_flow_with_review_storage(transport, false).await
}

async fn full_flow_with_review_storage(transport: &str, postgres: bool) -> Result<()> {
    run_fixture(transport, postgres, false).await
}

/// Corrupt just the physical projection in the verified test namespace.
/// Normal deletes through the repository must refuse a referenced version.
async fn lose_version(pool: &sqlx::PgPool, run: RunId, source: &Value) -> Result<()> {
    let fault = crate::pg_fixture::server().await?;
    crate::pg_fixture::require_owner(pool, fault.clone()).await?;
    let store = db::session_store::connection::identity(&mut *pool.acquire().await?).await?;
    let name = source["name"].as_str().context("missing source name")?;
    let generation = source["producing_generation"].as_i64().context("missing generation")?;
    let hash = source["source_sha256"].as_str().context("missing source digest")?;
    let removed = sqlx::query(
        "DELETE FROM public.workflow_output_versions
          WHERE store_id=$1 AND run_id=$2 AND name=$3 AND generation=$4 AND sha256=$5"
    ).bind(store).bind(run.to_string()).bind(name).bind(generation).bind(hash)
        .execute(&fault).await?;
    assert_eq!(removed.rows_affected(), 1);
    fault.close().await;
    Ok(())
}

async fn run_fixture(transport: &str, postgres: bool, retry_usage: bool) -> Result<()> {
    run_fixture_with_cold(transport, postgres, retry_usage, None).await
}

async fn run_fixture_with_cold(
    transport: &str,
    postgres: bool,
    retry_usage: bool,
    cold_case: Option<cold_fan_in::Case>,
) -> Result<()> {
    let FrozenRun {
        mut pool,
        run_id,
        mut database_url,
        _dir,
    } = frozen_run(transport, false).await?;
    let route = db::review_storage::route(&pool,run_id).await?;
    anyhow::ensure!(route.backend == db::review_storage::POSTGRES_BACKEND &&
        route.epoch == 1 && route.state=="active","missing_postgresql_route");

    let state = Arc::new(Mutex::new(FlowState::default()));
    let start_runtime = |pool: &sqlx::PgPool| {
        let events = engine::event_bus::new_bus(128);
        let queue = WorkQueue::new(pool.clone());
        let orchestrator = Arc::new(Orchestrator::new(
            pool.clone(),
            events.clone(),
            queue.clone(),
        ));
        let runtime = Arc::new(acp::AcpRuntimeManager::new_with_adapters(vec![Arc::new(
            Provider {
                state: state.clone(),pool:pool.clone(),repair_aggregate:!postgres && !retry_usage,
            },
        )]));
        let executor =
            BackgroundExecutor::new(pool.clone(), queue, orchestrator.clone(), runtime, events);
        (orchestrator, executor)
    };
    let (mut orchestrator, mut executor) = start_runtime(&pool);
    let mut cold_cleanup=None;
    let mut before_aggregation = None;
    let mut checked_continuation = false;
    state.lock().unwrap().reject_first_writer = retry_usage;
    let mut retried = false;
    let mut checked_first_delivery = false;
    let mut reconstructed_source = None;
    let mut retained_source_reconstructed: Option<(Value, String)> = None;
    let mut cold_applied = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(240);
    loop {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "{transport}: runtime flow did not settle before bounded deadline"
        );
        let cold_ready = {
            let observed = state.lock().unwrap();
            observed.review_calls == 8 && observed.aggregates == 1
        };
        if let Some(case) = cold_case.filter(|_| !cold_applied && cold_ready) {
            drop(executor);
            drop(orchestrator);
            let origin = state.lock().unwrap().origin_a.clone()
                .context("cold fan-in lacks genuine retained origin")?;
            let mut cold = cold_fan_in::reopen(&pool, run_id, _dir.path(), case, &origin).await?;
            pool = cold.pool.clone();
            anyhow::ensure!(postgres && !retry_usage, "incompatible cold scenario");
            (orchestrator, executor) = start_runtime(&pool);
            cold.verify_attempt(&executor, &state, run_id).await?;
            if case.semantic_failure() {
                db::review_storage::validation_prefetch::shutdown(&pool).await?;
                cold.backend.close().await;
                pool.close().await;
                cold.cleanup.await??;
                return Ok(());
            }
            cold_cleanup=Some((cold.backend,cold.cleanup));
            cold_applied = true;
        }
        // The repair variant injects physical projection loss in the isolated
        // PostgreSQL fixture. The second variant exercises intact locators.
        if transport == "versioned_api" && !postgres && reconstructed_source.is_none() {
            for item in work_items::list_by_run(&pool, run_id)
                .await?
                .into_iter()
                .filter(|item| item.status == db::work_item::WorkItemStatus::Pending)
            {
                let payload: Value = serde_json::from_str(&item.payload_json)?;
                if payload["task_name"] != "refine_proposal" {
                    continue;
                }
                let corpus_ref = payload["p113_review_context"]["inputs"]
                    .as_array()
                    .context("missing actual queued handoff")?
                    .iter()
                    .find(|reference| reference["name"] == "review_corpus_bundle_v2")
                    .context("queued corpus missing")?;
                let corpus = workflow_outputs::read_at(
                    &pool,
                    run_id,
                    "review_corpus_bundle_v2",
                    corpus_ref["producing_generation"].as_i64().unwrap(),
                )
                .await?
                .unwrap();
                let manifest: Value = serde_json::from_str(&corpus.content)?;
                let source = manifest["selected_review_versions"][1].clone();
                lose_version(&pool, run_id, &source).await?;
                reconstructed_source = Some(source);
                break;
            }
        }
        if transport == "versioned_api"
            && !postgres
            && retained_source_reconstructed.is_none()
            && state.lock().unwrap().aggregates == 2
        {
            for item in work_items::list_by_run(&pool, run_id)
                .await?
                .into_iter()
                .filter(|item| item.status == db::work_item::WorkItemStatus::Pending)
            {
                let payload: Value = serde_json::from_str(&item.payload_json)?;
                if !payload["task_name"]
                    .as_str()
                    .is_some_and(|task| task.starts_with("dynamic_review_"))
                {
                    continue;
                }
                assert!(payload.get("p113_reviewer_assignment").is_none(),
                    "fresh reviewer queue still embeds the assignment");
                assert!(payload["reviewer_assignment_ref"].is_object());
                let assignment=db::repos::review_context::reviewer_assignments::resolve_assignment_conn(&mut *pool.acquire().await?,run_id,&item.id,&payload).await?;
                let source = serde_json::to_value(assignment)?["items"][0]["criteria"][0]
                    ["sources"][0]["source"]
                    .clone();
                let name = source["name"]
                    .as_str()
                    .context("retained assignment source missing")?;
                let generation = source["producing_generation"]
                    .as_i64()
                    .context("retained source generation missing")?;
                let original = workflow_outputs::read_at(&pool, run_id, name, generation)
                    .await?
                    .context("original retained source missing before fault injection")?;
                // Keep a disjoint cold fixture before the last reviewer
                // starts. Retrying a completed claim would destroy its receipt.
                if let Some(seed) = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_LOAD_SEED") {
                    let dir = std::path::PathBuf::from(seed).with_extension("assignments");
                    std::fs::create_dir(&dir)?;
                    db::session_store::flush_execution(&pool).await?;
                    let point = db::review_storage::recovery::cold::seal_owned(
                        &pool, &dir.join("archive"), None,
                    ).await?;
                    let description = json!({
                        "source_instance": std::env::var("REVIEW_STORAGE_TEST_INSTANCE")?,
                        "run_id":run_id, "parent":item.id, "point":point,
                    });
                    std::fs::write(dir.join("manifest.json"), serde_json::to_vec(&description)?)?;
                }
                lose_version(&pool, run_id, &source).await?;
                retained_source_reconstructed = Some((source, original.content));
                break;
            }
        }
        if !checked_continuation && state.lock().unwrap().aggregates == 2 {
            let view = db::repos::review_context::readback(&pool, run_id).await?;
            if let Some(origin) = view.passes.iter().find(|pass| {
                pass.items
                    .iter()
                    .any(|item| item.item_id == "mutable" && item.item_revision == 2)
            }) {
                let statuses = origin
                    .items
                    .iter()
                    .map(|item| (item.item_id.as_str(), item.status))
                    .collect::<std::collections::BTreeMap<_, _>>();
                use domain::review_context::ReviewItemStatus::*;
                assert_eq!(
                    statuses["merged"], Verified,
                    "{transport}: aggregator invalidated verified sibling"
                );
                assert_eq!(
                    statuses["open-sibling"], Open,
                    "{transport}: aggregator invalidated open sibling"
                );
                assert_eq!(statuses["mutable"], Unverified);
                assert_eq!(origin.verified_item_count, 1);
                assert_eq!(origin.history.len(), 12);
                let merged = origin
                    .scope_plan
                    .items
                    .iter()
                    .find(|i| i.item_id == "merged")
                    .unwrap();
                let obligation = merged.obligation.as_ref().unwrap();
                assert!(!obligation.required);
                assert_eq!(obligation.owner_class, "proposal_writer");
                assert_eq!(
                    obligation.status_basis,
                    "Selected reviewers identified the finding"
                );
                assert_eq!(merged.criteria.len(), 4);
                let mut sources = std::collections::BTreeSet::new();
                let mut criterion_ids = std::collections::BTreeSet::new();
                for c in &merged.criteria {
                    assert!(criterion_ids.insert(&c.criterion_id));
                    assert_eq!(c.sources.len(), 1);
                    assert_eq!(
                        c.sources[0].selector,
                        domain::review_context::EvidenceSelector::JsonPointer {
                            pointer: "/issues/0".into()
                        }
                    );
                    assert_eq!(c.source_issue_ids.len(), 1);
                    assert_eq!(c.source_issue_ids[0].issue_id, "same-local-id");
                    assert_eq!(c.sources[0].source, c.source_issue_ids[0].source);
                    assert!(sources.insert(c.sources[0].source.name.clone()));
                }
                assert_eq!(
                    origin.answered_item_count, 3,
                    "one answer per item, not per source"
                );
                assert_eq!(origin.decisions.len(), 12);
                let before: &domain::review_context::ReviewPassReadback = before_aggregation
                    .as_ref()
                    .context("missing selected review checkpoint")?;
                assert_eq!(origin.decisions, before.decisions);
                assert_eq!(origin.history, before.history);
                assert!(
                    origin.scope_plan.assignments.is_empty(),
                    "the aggregate has no independent authority"
                );
                for sibling in ["merged", "open-sibling"] {
                    let before_authority = before
                        .items
                        .iter()
                        .find(|i| i.item_id == sibling)
                        .unwrap()
                        .decision_authority
                        .as_ref()
                        .unwrap();
                    let after_authority = origin
                        .items
                        .iter()
                        .find(|i| i.item_id == sibling)
                        .unwrap()
                        .decision_authority
                        .as_ref()
                        .unwrap();
                    assert_eq!(after_authority, before_authority);
                    assert_eq!(after_authority.review_pass_id, before.review_pass_id);
                    assert_eq!(after_authority.current_decisions.len(), 4);
                }
                assert!(origin
                    .items
                    .iter()
                    .find(|i| i.item_id == "mutable")
                    .unwrap()
                    .decision_authority
                    .is_none());
                if !postgres {
                    drop(executor);
                    drop(orchestrator);
                    pool.close().await;
                    pool = crate::pg_fixture::registered(&database_url).await?;
                    (orchestrator, executor) = start_runtime(&pool);
                    let (stage, generation, source) = state
                        .lock()
                        .unwrap()
                        .repaired_aggregate
                        .clone()
                        .context("missing aggregate reconstruction fault")?;
                    let record = workflow_outputs::read_at(
                        &pool,
                        run_id,
                        source["name"].as_str().unwrap(),
                        source["producing_generation"].as_i64().unwrap(),
                    )
                    .await?
                    .context("missing repaired selected source")?;
                    assert_eq!(record.content, source["content"]);
                    let dangling: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM review_storage_acceptances a
                        WHERE NOT EXISTS (SELECT 1 FROM workflow_output_versions v
                            WHERE v.run_id=a.run_id AND v.generation=a.generation)")
                        .fetch_one(&pool).await?;
                    assert_eq!(
                        dangling, 0,
                        "source reconstruction must restore all locator references"
                    );
                    let diagnostic: Value = serde_json::from_str(
                        &stages::find_by_id(&pool, stage.parse()?)
                            .await?
                            .unwrap()
                            .validation_failure_json
                            .context("repair diagnostic missing")?,
                    )?;
                    let diagnosis = &diagnostic["selection_source_reconstruction"];
                    assert_eq!(diagnosis["run_id"], json!(run_id));
                    assert_eq!(diagnosis["review_pass_id"], stage);
                    assert_eq!(diagnosis["attempt_number"], 1);
                    assert_eq!(diagnosis["manifest_generation"], generation);
                    assert_eq!(diagnosis["reason"], "selection_manifest_reconstructed");
                    assert_eq!(
                        diagnosis["sources"][0]["source_sha256"],
                        source["source_sha256"]
                    );
                    assert_new_enrollment_closed(&pool, run_id).await?;
                    assert_eq!(
                        db::repos::review_context::readback(&pool, run_id).await?,
                        view
                    );
                }
                checked_continuation = true;
            }
        }
        if !retry_usage && !checked_first_delivery && state.lock().unwrap().writer_execution_ids.len() == 1 {
            let snapshot = db::repos::review_context::readback_json(&pool, run_id).await?;
            assert_eq!(
                snapshot["delivery_distribution"]["released"]["count"], 1,
                "missing end-to-end release observation after successful writer delivery"
            );
            checked_first_delivery = true;
        }
        let maybe_origin = {
            let state = state.lock().unwrap();
            if !state.verified_a_observed && state.aggregates == 1 {
                state.origin_a.clone()
            } else {
                None
            }
        };
        if let Some(origin) = maybe_origin {
            let readback = db::repos::review_context::readback(&pool, run_id).await?;
            if let Some(pass) = readback.passes.into_iter().find(|pass| {
                pass.source_review_pass_id == origin["source_review_pass_id"].as_str().unwrap()
                    && pass.verified_item_count == 1
            }) {
                before_aggregation = Some(pass);
                state.lock().unwrap().verified_a_observed = true;
            }
        }
        let run = runs::find_by_id(&pool, run_id).await?.unwrap();
        if retry_usage && state.lock().unwrap().writer_execution_ids.len() == 2 {
            let writer_ids = state.lock().unwrap().writer_execution_ids.clone();
            drop(executor);
            drop(orchestrator);
            pool.close().await;
            let reopened = crate::pg_fixture::registered(&database_url).await?;
            let projected = db::repos::review_context::readback_json(&reopened, run_id).await?;
            let usage = &projected["provider_usage"];
            let calls = usage["calls"]
                .as_array()
                .context("missing durable all-call usage")?;
            let writers: Vec<_> = calls
                .iter()
                .filter(|row| {
                    writer_ids
                        .contains(&row["agent_execution_id"].as_str().unwrap_or("").to_string())
                })
                .collect();
            anyhow::ensure!(
                writers.len() == 2,
                "expected exactly both actual writer calls: {writers:?}"
            );
            for (row, input, output, cached, attempt, outcome) in [
                (writers[0], 51, 13, 17, 1, "failed"),
                (writers[1], 23, 7, 5, 2, "completed"),
            ] {
                assert_eq!(row["input_tokens"], input);
                assert_eq!(row["output_tokens"], output);
                assert_eq!(row["cached_input_tokens"], cached);
                assert_eq!(row["attempt_number"], attempt);
                assert_eq!(row["execution_status"], outcome);
                assert!(row["duration_us"].is_u64());
                assert!(row["input_generation"].is_i64());
                assert!(row["review_pass_id"].is_string());
            }
            assert_eq!(writers[0]["review_pass_id"], writers[1]["review_pass_id"]);
            assert_eq!(usage["input_tokens"], 74);
            assert_eq!(usage["output_tokens"], 20);
            assert_eq!(usage["cached_input_tokens"], 22);
            let distribution = &projected["delivery_distribution"];
            assert_eq!(distribution["released"]["count"], 2);
            let samples = distribution["samples"].as_array().context("missing package samples")?;
            for (index, sample) in samples.iter().enumerate() {
                assert_eq!(sample["attempt_number"], index + 1);
                assert_eq!(sample["outcome"], "released");
                assert_eq!(sample["review_pass_id"],writers[index]["review_pass_id"]);
                assert!(sample["accepted_review_generation"].is_i64());
                let invoke = work_items::list_by_run(&reopened, run_id).await?.into_iter()
                    .find(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent
                        && serde_json::from_str::<Value>(&item.payload_json).ok()
                            .is_some_and(|p| p["stage_execution_id"] == sample["stage_execution_id"]))
                    .context("missing queued writer")?;
                let payload: Value = serde_json::from_str(&invoke.payload_json)?;
                let start=payload["p113_package_started_at_us"].as_i64().unwrap();
                assert_eq!(sample["started_at_us"], start);
                assert_eq!(sample["duration_us"], sample["finished_at_us"].as_i64().unwrap() - start);
            }
            eprintln!("{transport} writer retries: {} actual calls, 74 input/20 output/22 cached; two delivery samples, p95 {} µs",
                writers.len(), distribution["released"]["p95_us"]);
            return Ok(());
        }
        if run.status == RunStatus::Completed {
            break;
        }
        if run.status == RunStatus::Blocked {
            if retry_usage && !retried && state.lock().unwrap().writer_execution_ids.len() == 1 {
                use domain::commands::{CallerContext, Command, RetryStageCmd};
                let handler = engine::command_handler::CommandHandler::new(
                    pool.clone(),
                    engine::event_bus::new_bus(32),
                    WorkQueue::new(pool.clone()),
                );
                handler
                    .handle(
                        Command::RetryStage(RetryStageCmd {
                            run_id,
                            stage_id: "state_5_proposal_refined".into(),
                            consume_quota_budget_now: false,
                            agent_execution_id: None,
                            legacy_discovery_override_policy: None,
                            legacy_discovery_override_reason: None,
                            operator_instruction: None,
                            request_id: Some(uuid::Uuid::new_v4().to_string()),
                        }),
                        CallerContext::test_fixture(),
                    )
                    .await?;
                retried = true;
                continue;
            }
            let current = stages::list_by_run(&pool, run_id).await?;
            anyhow::bail!(
                "{transport} blocked at {:?}: {current:?}",
                run.current_state
            );
        }
        match Box::pin(executor.process_next_item()).await {
            Ok(false) => {
                orchestrator.advance_run(run_id).await?;
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            Ok(true) => {}
            Err(error) => {
                if retry_usage && !retried && state.lock().unwrap().writer_execution_ids.len() == 1
                {
                    continue;
                }
                let failures:Vec<(String,String,Option<i64>,Option<String>,Option<String>)>=sqlx::query_as("SELECT a.agent_id,a.status,f.valid_required_outputs,f.output_settlement,f.failure_kind FROM agent_executions a LEFT JOIN agent_execution_runtime_facts f ON f.agent_execution_id=a.id JOIN stage_executions s ON s.id=a.stage_execution_id WHERE s.run_id=$1")
                    .bind(run_id.to_string()).fetch_all(&pool).await?;
                return Err(error.context(format!(
                    "{transport} processing {:?}, facts {failures:?}, stages {:?}",
                    run.current_state,
                    stages::list_by_run(&pool, run_id).await?
                )));
            }
        }
    }
    let run = runs::find_by_id(&pool, run_id).await?.unwrap();
    anyhow::ensure!(cold_case.is_none() || cold_applied, "cold fan-in checkpoint was not exercised");
    assert_eq!(
        run.status,
        RunStatus::Completed,
        "{transport}: {:?}",
        stages::list_by_run(&pool, run_id).await?
    );
    let distribution = db::repos::review_context::readback_json(&pool, run_id).await?
        ["delivery_distribution"]
        .clone();
    assert_eq!(
        distribution["released"]["count"], 2,
        "missing complete seven/eight-input package releases"
    );
    assert!(distribution["released"]["p95_us"].as_u64().unwrap() > 0);
    let state = state.lock().unwrap();
    assert_eq!(state.normalizer_calls, 1);
    assert_eq!(state.aggregates, 3);
    assert!(checked_continuation);
    assert_eq!(state.refinements.len(), 2);
    assert_eq!(state.refinements[0].len(), 7);
    assert_eq!(state.refinements[1].len(), 8);
    assert_eq!(state.decomposition_calls, 2);
    assert_eq!(state.review_calls, 12);
    assert!(
        state.verified_a_observed,
        "A must be fully verified on proposal2 during actual R2 fan-in"
    );
    assert!(
        state.retained_assignment_observed,
        "R3 must receive A despite its omission from the latest backlog"
    );
    let retained = db::repos::review_context::readback(&pool, run_id).await?;
    let origin = state.origin_a.as_ref().unwrap();
    let pass = retained
        .passes
        .iter()
        .find(|pass| {
            pass.source_review_pass_id == origin["source_review_pass_id"].as_str().unwrap()
        })
        .context("retained origin A missing")?;
    assert!(pass.is_current_revision);
    assert_eq!(pass.verified_item_count, 0);
    assert_eq!(pass.reopened_item_count, 1);
    assert_eq!(
        pass.items[0].status,
        domain::review_context::ReviewItemStatus::Open
    );
    assert_eq!(
        pass.decisions.len(),
        16,
        "duplicate R3 delivery must add no decision"
    );
    assert_eq!(
        pass.history.len(),
        16,
        "duplicate R3 delivery must add no state event"
    );
    assert_eq!(
        pass.history.iter().filter(|event| event.reopened).count(),
        1
    );
    assert!(pass
        .history
        .iter()
        .any(|event| event.status == domain::review_context::ReviewItemStatus::Verified));
    let frontier = workflow_outputs::current_generation(&pool, run_id).await?;
    assert!(
        workflow_outputs::read_at(&pool, run_id, "proposal_feedback_coverage", frontier)
            .await?
            .is_some()
    );
    let admitted: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_source_release_admissions WHERE run_id=$1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await?;
    assert!(admitted >= 20);
    let source_restored = reconstructed_source.is_some();
    if let Some(source) = reconstructed_source {
        let restored = workflow_outputs::read_at(
            &pool,
            run_id,
            source["name"].as_str().unwrap(),
            source["producing_generation"].as_i64().unwrap(),
        )
        .await?
        .context("exact source projection was not restored")?;
        assert_eq!(restored.sha256, source["source_sha256"]);
        assert_eq!(restored.content, source["content"]);
        assert!(stages::list_by_run(&pool, run_id)
            .await?
            .iter()
            .any(|stage| stage
                .validation_failure_json
                .as_ref()
                .is_some_and(|text| text.contains("selection_manifest_reconstructed"))));
        let enabled: bool =
            sqlx::query_scalar("SELECT enabled=1 FROM review_context_admission WHERE singleton=1")
                .fetch_one(&pool)
                .await?;
        assert!(!enabled);
    }
    if transport == "versioned_api" && !postgres {
        let (source, content) =
            retained_source_reconstructed.context("old-origin source loss was not exercised")?;
        let restored = workflow_outputs::read_at(
            &pool,
            run_id,
            source["name"].as_str().unwrap(),
            source["producing_generation"].as_i64().unwrap(),
        )
        .await?
        .context("old-origin source was not reconstructed")?;
        assert_eq!(restored.sha256, source["source_sha256"]);
        assert_eq!(restored.content, content);
        assert!(stages::list_by_run(&pool, run_id)
            .await?
            .iter()
            .any(|stage| stage
                .validation_failure_json
                .as_ref()
                .is_some_and(|packet| packet.contains("retained_source_reconstruction_count"))));
    }
    assert!(work_items::list_by_run(&pool, run_id)
        .await?
        .iter()
        .filter(|item| item.kind == db::work_item::WorkItemKind::InvokeAgent)
        .all(|item| item.status == db::work_item::WorkItemStatus::Completed));
    let shadow_json: Vec<String> = sqlx::query_scalar(
        "SELECT result_json FROM review_context_shadow_results WHERE run_id=$1 ORDER BY forge.field(result_json,'$.admission_revision')",
    )
    .bind(run_id.to_string())
    .fetch_all(&pool)
    .await?;
    let shadows = shadow_json
        .into_iter()
        .map(|text| {
            serde_json::from_str::<db::repos::review_context_admission::ShadowResult>(&text)
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(shadows.len(), 2);
    for shadow in &shadows {
        let mut hashed = shadow.clone();
        hashed.shadow_sha256.clear();
        assert_eq!(
            db::evidence_spool::sha256_hex(&serde_json::to_vec(&hashed)?),
            shadow.shadow_sha256
        );
        assert_eq!(shadow.status, "pass");
        assert_eq!(shadow.decision, "release");
        assert!(shadow.access_verified && shadow.mismatch_dimensions.is_empty());
        assert_eq!(shadow.expected_projection, shadow.actual_projection);
    }
    let shadow = shadows.last().context("missing actual runtime shadow")?;
    let scope_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM review_scope_plans WHERE run_id=$1")
            .bind(run_id.to_string())
            .fetch_one(&pool)
            .await?;
    assert!(scope_count > 0);
    // Optional portable load corpus. This exports the real completed aggregate
    // fixture only after every settlement/source-authority assertion above.
    // Nothing creates or rewrites accepted rows or admission flags for load.
    if transport == "versioned_api" && !postgres {
        if let Some(destination) = std::env::var_os("CHAINWORKS_REVIEW_STORAGE_LOAD_SEED") {
            export_completed_review_load_seed(&pool, run_id, std::path::Path::new(&destination)).await?;
        }
    }
    if let Some(report_dir) = std::env::var_os("CHAINWORKS_REVIEW_CONTEXT_RUNTIME_REPORT") {
        use std::io::Write;
        let tested_build = db::repos::review_context_admission::NativeBuild::capture(cfg!(debug_assertions))?;
        let report = json!({"tested_build":tested_build,"schema_version":"review_context_gate_runtime_v1","transport":transport,"status":"pass","decision":"release",
            "run_id":run_id,"review_pass_id":shadow.review_pass_id,"shadow_id":shadow.shadow_id,"shadow_sha256":shadow.shadow_sha256,
            "admission_revision":shadow.admission_revision,"ordinary_input_count":state.refinements[0].len(),"split_input_count":state.refinements[1].len(),
            "initial_normalizer":state.normalizer_calls==1,"source_restored":source_restored,"scope_count":scope_count,
            "shadow_result":shadow,"source_refs":shadow.expected_projection["sources"],"shadow_results":shadows});
        let report_dir = std::path::PathBuf::from(report_dir);
        std::fs::create_dir_all(&report_dir)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(report_dir.join(format!("{transport}.json")))?;
        file.write_all(&serde_json::to_vec_pretty(&report)?)?;
        file.sync_all()?;
    }
    // The full readback, provenance and delivery assertions above still
    // use the restored owner. Retire its separate body reader last.
    drop(state);
    if let Some((reader,cleanup))=cold_cleanup {
        db::review_storage::validation_prefetch::shutdown(&pool).await?;
        reader.close().await;
        pool.close().await;
        cleanup.await??;
    }
    Ok(())
}

async fn export_completed_review_load_seed(
    pool: &sqlx::PgPool,
    run_id: RunId,
    destination: &std::path::Path,
) -> Result<()> {
    use db::{repos::review_source_access::Recipient, review_storage::accepted_list};
    anyhow::ensure!(runs::find_by_id(pool, run_id).await?.unwrap().status == RunStatus::Completed);
    let page = accepted_list::list(pool, &Recipient::Principal {
        run_id, principal_id: "p117-isolated-operator".into(),
    }, &accepted_list::ListRequest { limit: 100, ..Default::default() }).await?;
    anyhow::ensure!(
        page.items.len() == 12 && page.next_after.is_none(),
        "registered native load seed requires a complete list of 12 accepted occurrences"
    );
    let mut exact_sources = std::collections::HashMap::new();
    for source in page.items.iter().flat_map(|item| &item.sources) {
        source.validate()?;
        let version = (source.run_id, &source.name, source.producing_generation);
        let sha = exact_sources.entry(version).or_insert(&source.source_sha256);
        anyhow::ensure!(
            *sha == &source.source_sha256,
            "registered source version has conflicting hashes"
        );
    }
    anyhow::ensure!(
        exact_sources.len() == 15,
        "registered native load seed requires 15 distinct exact sources"
    );
    anyhow::ensure!(!destination.exists(), "native load seed destination already exists");
    std::fs::create_dir_all(destination)?;
    db::session_store::flush(&pool).await?;
    db::session_store::flush_execution(&pool).await?;
    let instance=std::env::var("REVIEW_STORAGE_TEST_INSTANCE")?;
    let archive=destination.join("execution-archive");
    let point=db::review_storage::recovery::cold::seal_owned(pool,&archive,None).await?;
    anyhow::ensure!(point.seal.position()==1);
    let accepted_publications: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_output_generations WHERE run_id=$1")
        .bind(run_id.to_string()).fetch_one(pool).await?;
    let manifest = json!({
        "schema_version":"review_storage_load_seed_v1", "origin":"completed_native_review_context_fixture_v1",
        "run_id":run_id,"run_status":"completed","accepted_items":page.items,
        "accepted_publications":accepted_publications,"recovery_point":point,"source_instance":instance,
        "tested_build":db::repos::review_context_admission::NativeBuild::capture(cfg!(debug_assertions))?,
        "index_policy":"disposable PostgreSQL projections rebuilt from committed generations",
        "admission_policy":"original native fixture snapshot; no manufactured admission or caller success flags",
    });
    std::fs::write(destination.join("manifest.json"), serde_json::to_vec_pretty(&manifest)?)?;
    Ok(())
}

fn run_flow_test(transport: &'static str) -> Result<()> {
    // BackgroundExecutor's full production future needs the same headroom as
    // the repository's managed full-suite gate (RUST_MIN_STACK).
    std::thread::Builder::new()
        .name(format!("p113-{transport}"))
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(full_flow(transport))
        })?
        .join()
        .expect("review context fixture thread panicked")
}

#[test]
fn review_context_api_normal_flow_round_trips_three_reviews_and_both_refine_routes() -> Result<()> {
    run_flow_test("versioned_api")
}
#[test]
fn review_context_file_normal_flow_round_trips_three_reviews_and_both_refine_routes() -> Result<()>
{
    run_flow_test("files")
}

#[test]
#[ignore = "requires isolated PostgreSQL; executed by review-storage gate"]
fn review_storage_postgres_native_review_settlement_round_trips() -> Result<()> {
    std::thread::Builder::new()
        .name("review-storage-native-settlement".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(full_flow_with_review_storage("versioned_api", true))
        })?
        .join()
        .expect("native storage settlement fixture panicked")
}

#[test]
fn rejected_and_retried_writer_calls_retain_actual_usage_after_restart() -> Result<()> {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            for transport in ["files", "versioned_api"] {
                runtime.block_on(run_fixture(transport, false, true))?;
            }
            Ok(())
        })?
        .join()
        .expect("usage fixture thread panicked")
}

#[path = "review_context/p070.rs"]
mod p070;

#[path = "review_context/shared_token.rs"]
mod shared_token;

#[path = "review_context/staged_aggregate.rs"]
mod staged_aggregate;

#[path = "review_context/cold_fan_in.rs"]
mod cold_fan_in;

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
