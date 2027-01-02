/// One declared output of an API fixture task: name, contract id and required fields.
type ApiOutput<'a> = (&'a str, &'a str, &'a [&'a str]);

/// Workflow and catalog of a run with one compute stage. The task has the stage's name.
fn api_stage_snapshots(stage: &str, agent: &str, output: Option<ApiOutput<'_>>) -> (String, String) {
    let mut worker = serde_json::json!({ "id": agent, "backend_profile": "fixture_profile", "permission_profile": "ORCH", "prompt": "Work on the stage." });
    let mut contracts = serde_json::json!({ "LeadResolutionContract": {"format": "json", "required_fields": [
        "resolution_mode", "requires_operator_confirmation", "recommended_action", "rationale_summary"
    ]}});
    let mut paths = serde_json::json!({});
    let outputs: Vec<&str> = output.iter().map(|(name, ..)| *name).collect();
    if let Some((name, contract, required_fields)) = output {
        contracts[contract] = serde_json::json!({"format": "json", "machine_format": "json", "validation_mode": "strict_structured", "required_fields": required_fields});
        paths[name] = format!("${{CHAINWORKS_META_ROOT:-.chainworks}}/{name}.json").into();
        worker["output_contract"] = contract.into();
    }
    worker["outputs"] = serde_json::json!(outputs);
    let workflow = serde_json::json!({ "workflow": {"id": "api-fixture", "execution": {"artifact_transport": "versioned_api"}}, "initial_state": stage,
        "states": {stage: {"label": stage, "type": "compute", "owner": "fixture_lead",
            "run": {"sequence": [{"agent": agent, "task": stage, "inputs": [], "outputs": outputs}]}}} });
    let catalog = serde_json::json!({ "schema_version": 1, "backend_profiles": {"fixture_profile": {"provider": "claude"}},
        "permission_profiles": {"ORCH": {}}, "artifacts": paths, "contracts": contracts,
        "agents": [{"id": "fixture_lead", "system_role": "lead", "backend_profile": "fixture_profile", "permission_profile": "ORCH",
            "lead_resolution_contract": "LeadResolutionContract"}, worker] });
    (workflow.to_string(), catalog.to_string())
}

/// Start that stage through the orchestrator, so the queued payload is the production one.
/// `extra` replaces single payload fields, and the returned item is due now.
async fn seed_api_invocation(pool: &sqlx::PgPool,
    workspace: &str, (stage, agent): (&str, &str), output: Option<ApiOutput<'_>>, extra: serde_json::Value,
) -> (RunId, StageExecutionId, String) {
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    // A provider process is not started in a workspace behind a symlink, as macOS temporary directories are.
    let workspace = std::fs::canonicalize(workspace).map_or_else(|_| workspace.into(), |path| path.to_string_lossy().into_owned());
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace.clone();
    run.artifact_root = workspace.clone();
    run.chainworks_meta_root = Some(format!("{workspace}/.chainworks/runs/{run_id}"));
    run.current_state = Some(stage.into());
    run.workflow_yaml_path = Some("api-fixture.yaml".into());
    run.agent_catalog_yaml_path = Some("api-fixture-agents.yaml".into());
    let (workflow, catalog) = api_stage_snapshots(stage, agent, output);
    set_frozen_inputs(&mut run, workflow, catalog);
    runs::insert(pool, &run).await.unwrap();
    test_orchestrator(pool).advance_run(run_id).await.unwrap();
    let item = work_of_kind(pool, run_id, WorkItemKind::InvokeAgent).await.next().expect("the stage queues its only task");
    let mut payload: serde_json::Value = serde_json::from_str(&item.payload_json).unwrap();
    assert_eq!(payload["declared_outputs"].as_array().unwrap().len(), usize::from(output.is_some()));
    for (key, value) in extra.as_object().into_iter().flatten() { payload[key] = value.clone(); }
    sqlx::query("UPDATE work_items SET payload_json=$1, scheduled_at=$2 WHERE id=$3").bind(payload.to_string())
        .bind((Utc::now() - chrono::Duration::seconds(3)).to_rfc3339()).bind(&item.id).execute(pool).await.unwrap();
    let stage_id = payload["stage_execution_id"].as_str().unwrap().parse().unwrap();
    (run_id, stage_id, item.id)
}

/// The accepted record of an output at the run's newest generation.
async fn accepted_record(pool: &sqlx::PgPool, run_id: RunId, name: &str) -> Option<serde_json::Value> {
    use db::repos::workflow_outputs;
    let generation = workflow_outputs::current_generation(pool, run_id).await.unwrap();
    workflow_outputs::read_at(pool, run_id, name, generation).await.unwrap().map(|record| serde_json::from_str(&record.content).unwrap())
}

/// Only a stage in progress can publish. A fixture stage that is already finished is
/// put back to work for its output; returns the status to restore afterwards.
async fn open_stage(pool: &sqlx::PgPool, stage_id: StageExecutionId, status: &str) -> String {
    let previous: String = sqlx::query_scalar("SELECT status FROM stage_executions WHERE id=$1").bind(stage_id.to_string()).fetch_one(pool).await.unwrap();
    if previous == "completed" || status != "running" {
        sqlx::query("UPDATE stage_executions SET status=$1 WHERE id=$2").bind(status).bind(stage_id.to_string()).execute(pool).await.unwrap();
    }
    previous
}

/// Accept one output with its contract and index it, as the executor does after an agent turn.
async fn accept_contract_record(pool: &sqlx::PgPool,
    run_id: RunId, stage_id: StageExecutionId, (name, contract_id): (&str, &str), body: &str,
) -> Artifact {
    use db::repos::workflow_outputs::{self, CommitOutputs};
    use domain::artifact_contracts::{known_contract_id, parse_implementation_self_assessment_v2, ActiveArtifactGenerationInput,
        ContractParseContext, IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID};
    let outputs = std::collections::BTreeMap::from([(name.to_string(), body.to_string())]);
    let stage_status = open_stage(pool, stage_id, "running").await;
    let request = CommitOutputs { run_id, stage_execution_id: &stage_id.to_string(), agent_execution_id: None,
        expected_generation: workflow_outputs::current_generation(pool, run_id).await.unwrap(),
        idempotency_key: &uuid::Uuid::new_v4().to_string(), inputs: &[], outputs: &outputs };
    let prepared = workflow_outputs::prepare(pool, &request).await.unwrap();
    let mut tx = db::writer::begin_repository_transaction(pool, "workflow_outputs.commit").await.unwrap();
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await.unwrap();
    workflow_outputs::native::index_artifacts(&mut tx, &run_id.to_string(), generation, &serde_json::json!({name: [contract_id, "json"]})).await.unwrap();
    tx.commit().await.unwrap();
    open_stage(pool, stage_id, &stage_status).await;
    let uri = format!("chainworks://runs/{run_id}/workflow-outputs/{generation}/{name}");
    let artifact = artifacts::list_by_run(pool, run_id).await.unwrap().into_iter().find(|a| a.file_path == uri).expect("accepted record is indexed");
    if contract_id == IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID {
        let summary = parse_implementation_self_assessment_v2(&serde_json::from_str(body).unwrap(), ContractParseContext { run_id: run_id.to_string(),
            declared_contract_id: Some(contract_id.into()), canonical_artifact_path: uri.clone(), raw_artifact_path: Some(uri.clone()), ..Default::default() });
        let mut tx = pool.begin().await.unwrap();
        artifact_contracts::persist_implementation_self_assessment_summary_tx(&mut tx, run_id, artifact.id, contract_id, &summary, artifact.created_at).await.unwrap();
        tx.commit().await.unwrap();
    }
    if known_contract_id(contract_id) {
        let value: serde_json::Value = serde_json::from_str(body).unwrap();
        crate::contract_import::import_body(pool, ActiveArtifactGenerationInput { run_id, artifact_id: artifact.id, contract_id: contract_id.into(),
            canonical_path: name.into(), raw_path: uri.clone(), raw_status: value["status"].as_str().unwrap_or("unknown").into(), generation_id: uri,
            source_stage_execution_id: Some(stage_id.to_string()), output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            ..crate::test_records::artifact_generation() }, body.as_bytes()).await.unwrap();
    }
    artifact
}

/// Accept an output that has no contract projection.
async fn accept_record(pool: &sqlx::PgPool, run_id: RunId, stage_id: StageExecutionId, name: &str, body: &str) -> i64 {
    use db::repos::workflow_outputs::{self, CommitOutputs};
    let outputs = std::collections::BTreeMap::from([(name.to_string(), body.to_string())]);
    let stage_status = open_stage(pool, stage_id, "running").await;
    let generation = workflow_outputs::commit(pool, &CommitOutputs { run_id, stage_execution_id: &stage_id.to_string(), agent_execution_id: None,
        expected_generation: workflow_outputs::current_generation(pool, run_id).await.unwrap(),
        idempotency_key: &uuid::Uuid::new_v4().to_string(), inputs: &[], outputs: &outputs }).await.unwrap();
    open_stage(pool, stage_id, &stage_status).await;
    generation
}

/// Put a work item of an earlier attempt into the queue. The store accepts a
/// completed item only as the end of a claim, and an advance only as new work.
async fn enqueue_history(pool: &sqlx::PgPool, item: &db::work_item::WorkItem) {
    if item.kind == WorkItemKind::AdvanceRun {
        work_items::enqueue(pool, &db::work_item::WorkItem { status: WorkItemStatus::Pending, attempt_count: 0, last_error: None,
            scheduled_at: Utc::now() - chrono::Duration::seconds(3), ..item.clone() }).await.unwrap();
        if item.status == WorkItemStatus::Pending { return; }
        let claimed = work_items::claim_next_non_invoke(pool).await.unwrap();
        let claimed = match claimed { Some(claimed) => claimed, None => panic!("the advance is not claimable: {:?}", stored_work_item(pool, &item.id).await) };
        assert_eq!(claimed.id, item.id);
        if item.status == WorkItemStatus::Failed { work_items::fail(pool, &item.id, item.last_error.as_deref().unwrap()).await.unwrap(); }
        return;
    }
    let mut history = db::writer::begin_repository_transaction(pool, "test.historical_invoke").await.unwrap();
    let completed = item.status == WorkItemStatus::Completed;
    let stored = db::work_item::WorkItem { status: if completed { WorkItemStatus::Running } else { item.status.clone() }, ..item.clone() };
    work_items::enqueue_tx(&mut history, &stored).await.unwrap();
    if completed {
        sqlx::query("UPDATE work_items SET status='completed', completed_at=$1 WHERE id=$2").bind(Utc::now().to_rfc3339()).bind(&item.id)
            .execute(&mut **history).await.unwrap();
    }
    history.commit().await.unwrap();
}
