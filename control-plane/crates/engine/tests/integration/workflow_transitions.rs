fn write_transition_yaml_pair(dir: &std::path::Path, workflow_yaml: &str, catalog_yaml: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let (workflow_path, catalog_path) = (dir.join("workflow.yaml"), dir.join("catalog.yaml"));
    std::fs::write(&workflow_path, workflow_yaml).unwrap();
    std::fs::write(&catalog_path, catalog_yaml).unwrap();
    (workflow_path, catalog_path)
}

async fn wt_register_writer(pool: &sqlx::PgPool) {
    db::writer::register_shared_writer(pool, Arc::new(db::writer::DbWriter::new(pool.clone()))).await.unwrap();
}

async fn seed_chainworks_transition_run(pool: &sqlx::PgPool, tmp: &tempfile::TempDir, current_state: &str, review_transitions: Option<(&str, &str)>) -> (RunId, std::path::PathBuf) {
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    std::fs::create_dir_all(artifact_root.join("implementation")).unwrap();
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some(current_state.into());
    if let Some((pass_when, fail_when)) = review_transitions { freeze_review_transitions(&mut run, pass_when, fail_when); }
    else { run.workflow_yaml_path = Some(test_workflow_yaml_path()); run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path()); }
    runs::insert(pool, &run).await.unwrap();
    (run_id, artifact_root)
}

async fn prepare_compute_retry_run(pool: &sqlx::PgPool, idea_id: IdeaId, run_id: RunId, status: RunStatus) -> tempfile::TempDir {
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (workflow_path, catalog_path) = write_transition_yaml_pair(temp.path(), workflow_fixtures::COMPUTE_RETRY_WORKFLOW, workflow_fixtures::COMPUTE_RETRY_CATALOG);
    let mut run = make_run(run_id, idea_id, status);
    run.current_state = Some("build".into());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(pool, &run).await.unwrap();
    temp
}

async fn wt_seed_done_end_run(pool: &sqlx::PgPool, idea_id: IdeaId, run_id: RunId, status: RunStatus, workflow_yaml: &str) -> tempfile::TempDir {
    ideas::insert(pool, &make_idea(idea_id)).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (workflow_path, catalog_path) = write_transition_yaml_pair(temp.path(), workflow_yaml, workflow_fixtures::TERMINAL_WORKER_CATALOG);
    let mut run = make_run(run_id, idea_id, status);
    run.current_state = Some("done".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(pool, &run).await.unwrap();
    temp
}

async fn wt_seed_done_stage(
    pool: &sqlx::PgPool, stage_exec_id: StageExecutionId, run_id: RunId, status: StageStatus,
    settlement: Option<domain::stage::StageSettlementKind>, started_at: Option<chrono::DateTime<Utc>>,
) -> StageExecution {
    let mut stage = make_stage(stage_exec_id, run_id, status);
    stage.stage_id = "done".into();
    stage.label = "Done".into();
    stage.stage_type = Some("end".into());
    if let Some(s) = started_at { stage.started_at = s; }
    if settlement.is_some() { stage.settlement_kind = settlement; stage.completed_at = Some(Utc::now()); }
    stages::insert(pool, &stage).await.unwrap();
    stage
}

fn wt_write_rollout_sidecars(root: &std::path::Path, readback_rel: &str, negative_rel: &str) {
    let (readback, negative) = (root.join(readback_rel), root.join(negative_rel));
    std::fs::create_dir_all(readback.parent().unwrap()).unwrap();
    std::fs::create_dir_all(negative.parent().unwrap()).unwrap();
    std::fs::write(&readback, br#"{"schema_version":"operator_readback_v1"}"#).unwrap();
    std::fs::write(&negative, br#"{"schema_version":"rollout_contract_v1"}"#).unwrap();
}

async fn wt_invoke_items(pool: &sqlx::PgPool, run_id: RunId) -> Vec<db::work_item::WorkItem> {
    work_of_kind(pool, run_id, WorkItemKind::InvokeAgent).await.collect()
}

fn wt_assessment_json(
    contract_id: &str, complete: bool, green: bool,
    remaining: serde_json::Value, risks: Vec<&str>, tests_run: Vec<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "contract_id": contract_id, "implementation_complete": complete, "verification_green": green,
        "remaining_code_tasks": remaining, "handoff_tasks": [], "known_risks": risks,
        "tests_run": tests_run, "docs_impacted": []
    })
}

#[tokio::test]
async fn test_advance_run_consumes_pending_compute_retry_stage() {
    let pool = test_pool().await;
    let (idea_id, run_id, old_stage_exec_id) = new_stage_ids();
    let _workflow = prepare_compute_retry_run(&pool, idea_id, run_id, RunStatus::Blocked).await;
    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "build".into();
    old_stage.attempt_number = 1;
    stages::insert(&pool, &old_stage).await.unwrap();
    fixture_command(&make_command_handler(pool.clone()), Command::RetryStage(retry_stage_command(run_id, "build".into()))).await.unwrap();
    let pending_retry = stages::list_by_run(&pool, run_id).await.unwrap().into_iter()
        .find(|s| s.stage_id == "build" && s.attempt_number == 2).expect("RetryStage must create attempt=2");
    assert_eq!(pending_retry.status, StageStatus::Pending);
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    let build_stages: Vec<_> = stages_after.iter().filter(|s| s.stage_id == "build").collect();
    let invoke_items = wt_invoke_items(&pool, run_id).await;
    assert_eq!(
        (
            stored_stage(&pool, pending_retry.id).await.status, build_stages.len(),
            build_stages.iter().any(|s| s.id != old_stage_exec_id && s.id != pending_retry.id),
            invoke_items.len(), invoke_items[0].payload_json.contains(&pending_retry.id.to_string()),
        ),
        (StageStatus::Running, 2, false, 1, true),
        "advance_run must start the pending retry attempt and target it without forking an extra build stage"
    );
}

#[tokio::test]
async fn test_advance_run_kickstarts_running_compute_retry_without_invokes() {
    let pool = test_pool().await;
    let (idea_id, run_id, retry_stage_exec_id) = new_stage_ids();
    let _workflow = prepare_compute_retry_run(&pool, idea_id, run_id, RunStatus::Running).await;
    let mut retry_stage = make_stage(retry_stage_exec_id, run_id, StageStatus::Running);
    retry_stage.stage_id = "build".into();
    retry_stage.attempt_number = 2;
    retry_stage.retry_reason = Some("operator_retry".into());
    stages::insert(&pool, &retry_stage).await.unwrap();
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let invoke_items = wt_invoke_items(&pool, run_id).await;
    assert_eq!(
        (stored_stage(&pool, retry_stage_exec_id).await.status, invoke_items.len(), invoke_items[0].payload_json.contains(&retry_stage_exec_id.to_string())),
        (StageStatus::Running, 1, true),
        "running retry stages with no InvokeAgent rows must be kickstarted targeting the existing execution"
    );
}

#[tokio::test]
async fn test_self_loop_transition_creates_next_iteration_before_reentering() {
    let pool = test_pool().await;
    let (idea_id, run_id, completed_stage_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let temp = tempfile::tempdir().unwrap();
    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    std::fs::write(meta_root.join("self-assessment.json"), r#"{"seemingly_complete":false}"#).unwrap();
    let (workflow_path, catalog_path) = write_transition_yaml_pair(
        temp.path(),
        r#"
workflow:
  id: self-loop
variables:
  max_self_loop_cycles: 3
initial_state: loop
states:
  loop:
    label: Loop
    owner: worker
    run:
      sequence:
        - agent: worker
          task: implement
          outputs:
            - implementation_self_assessment
    loop:
      counter: self_loop_count
      max: vars.max_self_loop_cycles
    transitions:
      - to: done
        when: implementation_self_assessment.seemingly_complete == true
      - to: loop
        when: implementation_self_assessment.seemingly_complete == false
  done:
    label: Done
    type: end
    owner: worker
"#,
        r#"
artifacts:
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/self-assessment.json
backend_profiles:
  worker_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]
agents:
  - id: worker
    backend_profile: worker_profile
    system_role: lead
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    );
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("loop".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();
    let artifact = insert_transition_assessment(&pool, run_id, "loop", "worker", "implementation_self_assessment_v1", &meta_root.join("self-assessment.json")).await;
    let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&artifact.file_path).unwrap()).unwrap();
    activate_transition_assessment(&pool, &artifact, &raw).await;
    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Running);
    completed_stage.stage_id = "loop".into();
    completed_stage.label = "Loop".into();
    stages::insert(&pool, &completed_stage).await.unwrap();
    stages::settle(&pool, completed_stage_id, domain::stage::StageSettlementKind::Completed, Utc::now()).await.unwrap();

    let orchestrator = test_orchestrator(&pool);
    orchestrator.advance_run(run_id).await.unwrap();
    let loop_stages: Vec<_> = stages::list_by_run(&pool, run_id).await.unwrap().into_iter().filter(|s| s.stage_id == "loop").collect();
    assert_eq!(loop_stages.len(), 2, "self-loop transition must persist the next iteration before the queued re-entry runs");
    let next_iteration = loop_stages.iter().find(|s| s.iteration == 2).expect("self-loop must create iteration 2");
    assert_eq!((next_iteration.status.clone(), work_of_kind(&pool, run_id, WorkItemKind::AdvanceRun).await.count()), (StageStatus::Pending, 1));
    orchestrator.advance_run(run_id).await.unwrap();
    let invoke_items = wt_invoke_items(&pool, run_id).await;
    assert_eq!(
        (stored_stage(&pool, next_iteration.id).await.status, invoke_items.len(), invoke_items[0].payload_json.contains(&next_iteration.id.to_string())),
        (StageStatus::Running, 1, true),
        "queued self-loop re-entry must start iteration 2 and target it"
    );
}

#[tokio::test]
async fn test_end_state_self_transition_completes_run_without_reentering() {
    let pool = test_pool().await;
    let (idea_id, run_id, completed_stage_id) = new_stage_ids();
    let _tmp = wt_seed_done_end_run(&pool, idea_id, run_id, RunStatus::Running, r#"
workflow:
  id: end-self-loop
initial_state: done
states:
  done:
    label: Done
    type: end
    owner: worker
    run:
      sequence:
        - agent: worker
          task: finalize
          outputs: [run_report]
    transitions:
      - to: done
        when: "true"
"#).await;
    wt_seed_done_stage(&pool, completed_stage_id, run_id, StageStatus::Running, None, None).await;
    stages::settle(&pool, completed_stage_id, domain::stage::StageSettlementKind::Completed, Utc::now()).await.unwrap();
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let done_stages: Vec<_> = stages::list_by_run(&pool, run_id).await.unwrap().into_iter().filter(|s| s.stage_id == "done").collect();
    assert_eq!(
        (runs::find_by_id(&pool, run_id).await.unwrap().unwrap().status, done_stages.len(), work_of_kind(&pool, run_id, WorkItemKind::AdvanceRun).await.count()),
        (RunStatus::Completed, 1, 0),
        "end-state self-transition must complete without creating another stage or enqueueing re-entry"
    );
}

#[tokio::test]
async fn test_end_state_failed_retry_after_completed_attempt_keeps_run_completed() {
    let pool = test_pool().await;
    let (idea_id, run_id, completed_stage_id) = new_stage_ids();
    let _tmp = wt_seed_done_end_run(&pool, idea_id, run_id, RunStatus::Blocked, r#"
workflow:
  id: end-retry-idempotent
initial_state: done
states:
  done:
    label: Done
    type: end
    owner: worker
    run:
      sequence:
        - agent: worker
          task: finalize
          outputs: [run_report]
"#).await;
    let completed = wt_seed_done_stage(&pool, completed_stage_id, run_id, StageStatus::Completed, Some(domain::stage::StageSettlementKind::Completed), None).await;
    wt_seed_done_stage(&pool, StageExecutionId::new(), run_id, StageStatus::Failed, Some(domain::stage::StageSettlementKind::Failed), Some(completed.started_at + chrono::Duration::seconds(1))).await;
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let done_stages: Vec<_> = stages::list_by_run(&pool, run_id).await.unwrap().into_iter().filter(|s| s.stage_id == "done").collect();
    assert_eq!((runs::find_by_id(&pool, run_id).await.unwrap().unwrap().status, done_stages.len()), (RunStatus::Completed, 2));
}

#[tokio::test]
async fn test_code_writer_prompt_scopes_seemingly_complete_to_code_owned_work() {
    let temp = tempfile::tempdir().unwrap();
    let pool = file_backed_test_pool(&temp.path().join("prompt-scope.sqlite")).await;
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let (workflow_path, catalog_path) = write_transition_yaml_pair(
        temp.path(),
        r#"
workflow:
  id: code-writer-scope
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: continue_implementation
          outputs: [implementation_self_assessment]
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
      - to: implementation
        when: implementation_self_assessment.implementation_complete == false
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#,
        r#"
artifacts:
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/self-assessment.json
backend_profiles:
  code_writer_profile: { provider: codex }
  lead_profile: { provider: claude }
permission_profiles:
  ORCH: {}
contracts:
  implementation_self_assessment_v2:
    format: json
    required_fields: [status, implementation_complete, verification_green, remaining_code_tasks, handoff_tasks, known_risks, tests_run, docs_impacted]
  LeadResolutionContract:
    format: json
    required_fields: [resolution_mode, requires_operator_confirmation, recommended_action, rationale_summary]
agents:
  - id: lead
    system_role: lead
    backend_profile: lead_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
  - id: code_writer
    backend_profile: code_writer_profile
    output_contract: implementation_self_assessment_v2
"#,
    );
    let worktree_root = temp.path().join("worktree");
    std::fs::create_dir_all(&worktree_root).unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(temp.path().join(".chainworks").to_string_lossy().into_owned());
    run.worktree_root = Some(worktree_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let approved_path = temp.path().join(".chainworks/proposals/approved/proposal.md");
    std::fs::create_dir_all(approved_path.parent().unwrap()).unwrap();
    let readback_rel = "control-plane/contracts/rollout/operator-readback/prompt-scope.fixture.json";
    let negative_rel = "control-plane/contracts/rollout/negative/prompt-scope-unsafe-path.json";
    wt_write_rollout_sidecars(temp.path(), readback_rel, negative_rel);
    std::fs::write(&approved_path, serde_json::json!({
        "schema_version": "proposal_document_v1", "proposal_id": "prompt-scope", "proposal_revision_id": "prompt-scope-r1",
        "rollout_contract_v1": {
            "schema_version": "rollout_contract_v1", "applicability": "not_applicable",
            "not_applicable_justification": "Prompt-scope fixture does not exercise rollout.",
            "gate_aliases": ["prompt-scope"],
            "commands": {"allowlist": ["./scripts/test-gate.sh proposal-017"]},
            "migrations": {"not_applicable": true, "justification": "Prompt fixture."},
            "metrics": { "adoption_metric": "prompt_scope_fixture", "operational_metrics": ["prompt_scope_fixture_total"] },
            "readback_lanes": ["run_report"], "readback_fields": ["rollout_contract_status"],
            "readback_fixture": readback_rel, "operator_report_fields": ["rollout_contract_status"],
            "hold_conditions": [],
            "rollback_disposition": { "mode": "feature_flag_disable_or_enforcement_mode_permissive", "data_loss_risk": "none" },
            "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
            "negative_fixtures": { "unsafe_path_and_command": negative_rel }
        }
    }).to_string()).unwrap();
    artifacts::insert(&pool, &Artifact {
        stage_id: "implementation".into(), agent_id: "engine".into(),
        name: "approved_proposal".into(), contract_id: "approved_proposal".into(),
        format: ArtifactFormat::Markdown, file_path: ".chainworks/proposals/approved/proposal.md".into(),
        provider: "engine".into(), is_pinned: true, ..crate::test_records::test_artifact(run_id)
    }).await.unwrap();

    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let invoke_item = wt_invoke_items(&pool, run_id).await.into_iter().next().expect("code writer stage should enqueue InvokeAgent");
    let payload: serde_json::Value = serde_json::from_str(&invoke_item.payload_json).unwrap();
    let prompt = payload["prompt"].as_str().expect("InvokeAgent payload must include prompt");
    assert!(prompt.contains("do not use legacy self-assessment field names"), "code_writer prompt must prevent non-code/manual/release evidence blockers from forcing implementation self-loops");
    assert!(prompt.contains("remaining_code_tasks"), "code_writer prompt should ask for stable ownership classification fields");
    assert!(prompt.contains("handoff_tasks"), "code_writer prompt should route non-code blockers as handoff tasks");
}

struct HandoffWorkflow<'a> { workspace: &'a std::path::Path }

impl<'a> HandoffWorkflow<'a> {
    fn write(workspace: &'a std::path::Path, workflow_id: &str) -> Self {
        let workflow = format!(r#"
workflow:
  id: {workflow_id}
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: start_implementation
          inputs: [approved_proposal]
          outputs: [implementation_self_assessment]
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#);
        std::fs::write(workspace.join("workflow.yaml"), workflow).unwrap();
        std::fs::write(workspace.join("catalog.yaml"), workflow_fixtures::IMPLEMENTATION_CATALOG).unwrap();
        std::fs::create_dir_all(workspace.join(".chainworks")).unwrap();
        Self { workspace }
    }

    async fn insert_run(&self, pool: &sqlx::PgPool, idea_id: IdeaId, run_id: RunId) {
        let mut run = make_run(run_id, idea_id, RunStatus::Running);
        run.current_state = Some("implementation".into());
        run.workspace_root = self.workspace.to_string_lossy().into_owned();
        run.artifact_root = self.workspace.join("artifacts").to_string_lossy().into_owned();
        run.chainworks_meta_root = Some(self.workspace.join(".chainworks").to_string_lossy().into_owned());
        run.workflow_yaml_path = Some(self.workspace.join("workflow.yaml").to_string_lossy().into_owned());
        run.agent_catalog_yaml_path = Some(self.workspace.join("catalog.yaml").to_string_lossy().into_owned());
        runs::insert(pool, &run).await.unwrap();
    }
}

async fn insert_handoff_proposal(pool: &sqlx::PgPool, run_id: RunId, format: ArtifactFormat, path: &str, size: i64) {
    artifacts::insert(pool, &Artifact {
        stage_id: "proposal_review".into(), agent_id: "lead_orchestrator".into(),
        name: "proposal_current".into(), contract_id: "proposal_current".into(),
        format, file_path: path.into(), size_bytes: Some(size), provider: "codex".into(),
        is_pinned: true, ..crate::test_records::test_artifact(run_id)
    }).await.unwrap();
}

async fn start_implementation_stage(pool: &sqlx::PgPool, run_id: RunId, stage_execution_id: StageExecutionId) {
    let mut pending_stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
    pending_stage.stage_id = "implementation".into();
    pending_stage.label = "Implementation".into();
    stages::insert(pool, &pending_stage).await.unwrap();
    test_orchestrator(pool).advance_run(run_id).await.unwrap();
}

#[tokio::test]
async fn test_proposal_017_code_writer_start_missing_handoff_blocks_before_invoke() {
    let temp = tempfile::tempdir().unwrap();
    let pool = file_backed_test_pool(&temp.path().join("missing-handoff.sqlite")).await;
    let (idea_id, run_id, stage_execution_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    HandoffWorkflow::write(temp.path(), "code-writer-missing-handoff").insert_run(&pool, idea_id, run_id).await;
    start_implementation_stage(&pool, run_id, stage_execution_id).await;
    let handoff = workflow_conflicts::get_implementation_handoff_status(&pool, run_id).await.unwrap().expect("missing handoff status should be persisted");
    let conflict = workflow_conflicts::get_current_blocking_conflict(&pool, run_id).await.unwrap().expect("missing handoff should persist a current workflow conflict");
    assert_eq!(
        (
            wt_invoke_items(&pool, run_id).await.is_empty(),
            runs::find_by_id(&pool, run_id).await.unwrap().unwrap().status,
            stored_stage(&pool, stage_execution_id).await.status,
            handoff.status.as_str(), handoff.code_writer_start_status.as_str(),
            handoff.missing_input_artifacts.as_slice(), handoff.approved_proposal_present,
            conflict.reason, conflict.candidate_transitions[0].missing_artifacts.as_slice(),
        ),
        (
            true, RunStatus::Blocked, StageStatus::Blocked, "blocked_before_code", "blocked_before_code",
            ["approved_proposal".to_string()].as_slice(), false,
            WorkflowConflictReason::ImplementationHandoffUnavailable, handoff.missing_input_artifacts.as_slice(),
        )
    );
}

#[tokio::test]
async fn test_proposal_017_invalid_proposal_current_surfaces_fail_and_blocked_projection() {
    let temp = tempfile::tempdir().unwrap();
    let pool = file_backed_test_pool(&temp.path().join("invalid-proposal-current.sqlite")).await;
    wt_register_writer(&pool).await;
    let (idea_id, run_id, stage_execution_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let handoff = HandoffWorkflow::write(temp.path(), "code-writer-invalid-proposal-current");
    std::fs::write(temp.path().join("proposal-current.json"), br#"{"proposal_id":"087","proposal_revision_id":"p087-r6"},"rollout":{"mode":"observe"}"#).unwrap();
    handoff.insert_run(&pool, idea_id, run_id).await;
    insert_handoff_proposal(&pool, run_id, ArtifactFormat::Json, "proposal-current.json", 80).await;
    start_implementation_stage(&pool, run_id, stage_execution_id).await;
    let check = db::repos::rollout_contract_checks::find_terminal_rollout_contract_check_for_run(&pool, run_id.inner()).await.unwrap().expect("invalid proposal_current should produce rollout contract hold");
    let projection = db::repos::artifact_contracts::find_run_state_projection(&pool, run_id).await.unwrap().expect("blocked-before-code should rebuild run-state projection");
    assert_eq!(
        (
            runs::find_by_id(&pool, run_id).await.unwrap().unwrap().status,
            check.status.to_string().as_str(),
            check.failure_reasons.iter().any(|r| r == "invalid_proposal_current_artifact"),
            projection.run_state_json["status"].as_str(), projection.run_state_json["current_state"].as_str(),
        ),
        (RunStatus::Blocked, "fail", true, Some("blocked"), Some("implementation"))
    );
}

#[tokio::test]
async fn test_proposal_017_code_writer_start_snapshots_proposal_current_before_invoke() {
    let temp = tempfile::tempdir().unwrap();
    let pool = file_backed_test_pool(&temp.path().join("snapshot-handoff.sqlite")).await;
    wt_register_writer(&pool).await;
    let (idea_id, run_id, stage_execution_id) = new_stage_ids();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let handoff = HandoffWorkflow::write(temp.path(), "code-writer-handoff-snapshot");
    let readback_rel = "control-plane/contracts/rollout/operator-readback/p017-full-surface.fixture.json";
    let negative_rel = "control-plane/contracts/rollout/negative/p017-unsafe-path.json";
    wt_write_rollout_sidecars(temp.path(), readback_rel, negative_rel);
    let rollout_fields = [
        "rollout_contract_status", "rollout_contract_decision", "rollout_contract_failure_reasons",
        "rollout_contract_waiver_state", "rollout_contract_waiver_expires_at", "rollout_contract_enforcement_mode",
        "rollout_contract_enforcement_mode_reason", "rollout_contract_hold_conditions", "rollout_contract_rollback_disposition",
        "rollout_contract_source_lane", "rollout_contract_enabled_state", "rollout_contract_disabled_reason_code",
        "rollout_contract_action_id", "rollout_contract_operator_message", "rollout_contract_projection_integrity",
        "rollout_contract_cutover_policy_revision", "rollout_contract_diagnostic_redaction", "rollout_contract_next_steps",
    ];
    std::fs::write(temp.path().join("proposal-current.md"), serde_json::json!({
        "schema_version": "proposal_document_v1", "proposal_id": "017", "proposal_revision_id": "p017-r1",
        "rollout_contract_v1": {
            "schema_version": "rollout_contract_v1", "applicability": "required",
            "gate_aliases": ["proposal-017", "p017"],
            "commands": { "allowlist": ["./scripts/test-gate.sh proposal-017"] },
            "migrations": { "not_applicable": true, "justification": "No migration required for integration snapshot test." },
            "metrics": { "adoption_metric": "proposal_017_rollout_gate_percent", "operational_metrics": ["rollout_contract_lint_total{proposal_id,status,failure_reason}"] },
            "readback_lanes": ["run_report", "mcp", "release_receipt", "graphql"],
            "readback_fields": rollout_fields, "readback_fixture": readback_rel, "operator_report_fields": rollout_fields,
            "hold_conditions": [],
            "rollback_disposition": { "mode": "feature_flag_disable_or_enforcement_mode_permissive", "data_loss_risk": "none" },
            "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
            "negative_fixtures": { "unsafe_path_and_command": negative_rel }
        }
    }).to_string()).unwrap();
    handoff.insert_run(&pool, idea_id, run_id).await;
    insert_handoff_proposal(&pool, run_id, ArtifactFormat::Markdown, "proposal-current.md", 20).await;
    start_implementation_stage(&pool, run_id, stage_execution_id).await;
    assert!(!wt_invoke_items(&pool, run_id).await.is_empty(), "code_writer should be queued after engine-owned approved_proposal snapshot exists");
    let handoff = workflow_conflicts::get_implementation_handoff_status(&pool, run_id).await.unwrap().expect("handoff status should be persisted");
    let approved_artifact = artifacts::list_by_run(&pool, run_id).await.unwrap().into_iter()
        .find(|a| a.name == "approved_proposal").expect("engine should create approved_proposal artifact record");
    assert_eq!(
        (
            handoff.status.as_str(), handoff.code_writer_start_status.as_str(), handoff.approved_proposal_present,
            handoff.approved_proposal_artifact_id.as_deref(), handoff.approved_proposal_digest.is_some(),
            handoff.missing_handoff_outputs.is_empty(), temp.path().join(&approved_artifact.file_path).exists(),
        ),
        ("ready", "queued", true, Some(approved_artifact.id.to_string().as_str()), true, true, true)
    );
}

async fn insert_transition_assessment(pool: &sqlx::PgPool, run_id: RunId, stage_id: &str, agent_id: &str, contract_id: &str, raw_path: &std::path::Path) -> Artifact {
    let artifact = Artifact {
        stage_id: stage_id.into(), agent_id: agent_id.into(), name: "implementation_self_assessment".into(),
        contract_id: contract_id.into(), file_path: raw_path.to_string_lossy().into_owned(),
        provider: "test".into(), ..crate::test_records::test_artifact(run_id)
    };
    artifacts::insert(pool, &artifact).await.unwrap();
    artifact
}

async fn activate_transition_assessment(pool: &sqlx::PgPool, artifact: &Artifact, raw: &serde_json::Value) {
    use domain::artifact_contracts::{parse_implementation_self_assessment_v2, ContractParseContext, IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH, IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID};
    let (run_id, v2) = (artifact.run_id, artifact.contract_id == IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID);
    let active_summary = parse_implementation_self_assessment_v2(raw, ContractParseContext {
        run_id: run_id.to_string(), run_age: None, declared_contract_id: Some(artifact.contract_id.clone()),
        canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
        raw_artifact_path: Some(artifact.file_path.clone()), source_generation_id: None,
        artifact_created_at: Some(artifact.created_at), v2_generation_seen_for_run: v2, legacy_v1_generation_available: !v2,
    });
    artifact_contracts::persist_implementation_self_assessment_summary(pool, run_id, artifact.id, &artifact.contract_id, &active_summary, artifact.created_at).await.unwrap();
}

async fn wt_write_and_activate_assessment(pool: &sqlx::PgPool, run_id: RunId, stage_id: &str, raw_path: &std::path::Path, file_raw: &serde_json::Value, active_raw: &serde_json::Value) {
    use domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID;
    std::fs::write(raw_path, serde_json::to_vec_pretty(file_raw).unwrap()).unwrap();
    let artifact = insert_transition_assessment(pool, run_id, stage_id, "code_writer", IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID, raw_path).await;
    activate_transition_assessment(pool, &artifact, active_raw).await;
}

#[tokio::test]
async fn implementation_status_transitions_use_active_contract_summary() {
    use domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID;
    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let (run_id, artifact_root) = seed_chainworks_transition_run(&pool, &tmp, "state_7_implementation_started", None).await;
    let mut completed_stage = make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
    completed_stage.stage_id = "state_7_implementation_started".into();
    stages::insert(&pool, &completed_stage).await.unwrap();
    let file_raw = wt_assessment_json(
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID, false, true,
        serde_json::json!([{"summary":"raw file says loop","owner":"code_writer","blocking":true,"evidence":"this raw file must not drive transition truth"}]),
        vec![], vec![],
    );
    let active_raw = wt_assessment_json(
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID, true, false,
        serde_json::json!([]), vec!["verification blocked"], vec!["proposal-054: blocked"],
    );
    wt_write_and_activate_assessment(&pool, run_id, "state_7_implementation_started", &artifact_root.join("implementation/self-assessment.json"), &file_raw, &active_raw).await;
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    assert_eq!(runs::find_by_id(&pool, run_id).await.unwrap().unwrap().current_state.as_deref(), Some("state_9_implementation_reviewed"), "transition must use active summary status=blocked instead of raw file needs_code_fixes");
}

#[tokio::test]
async fn implementation_review_needs_code_fixes_blocks_manual_release_even_when_self_assessment_has_no_code_tasks() {
    use domain::artifact_contracts::{ActiveArtifactGenerationInput, IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID};
    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let (run_id, artifact_root) = seed_chainworks_transition_run(
        &pool, &tmp, "state_9_implementation_reviewed",
        Some(("implementation_self_assessment_v2.blocking_remaining_code_tasks == 0", "implementation_self_assessment_v2.blocking_remaining_code_tasks > 0")),
    ).await;
    let review_dir = artifact_root.join("review");
    std::fs::create_dir_all(&review_dir).unwrap();
    let mut completed_review_stage = make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
    completed_review_stage.stage_id = "state_9_implementation_reviewed".into();
    completed_review_stage.label = "Implementation reviewed against proposal".into();
    stages::insert(&pool, &completed_review_stage).await.unwrap();
    let self_assessment_raw = wt_assessment_json(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID, true, true, serde_json::json!([]), vec![], vec!["writer-owned checks passed"]);
    wt_write_and_activate_assessment(&pool, run_id, "state_8_implementation_continued", &artifact_root.join("implementation/self-assessment.json"), &self_assessment_raw, &self_assessment_raw).await;
    let review_summary_path = review_dir.join("implementation-summary.json");
    std::fs::write(&review_summary_path, serde_json::to_vec_pretty(&serde_json::json!({
        "status": "needs_code_fixes",
        "open_blockers": [{ "id": "BLOCK-001", "title": "pre-push found implementation blocker" }],
        "must_fix": ["fix reviewer-confirmed implementation blockers"],
        "recommended_next_step": "return_to_code_refine"
    })).unwrap()).unwrap();
    let review_artifact = Artifact {
        stage_id: "state_9_implementation_reviewed".into(), agent_id: "lead_orchestrator".into(),
        name: "implementation_review_summary".into(), contract_id: "implementation_review_summary_v1".into(),
        file_path: review_summary_path.to_string_lossy().into_owned(), provider: "test".into(),
        ..crate::test_records::test_artifact(run_id)
    };
    artifacts::insert(&pool, &review_artifact).await.unwrap();
    artifact_contracts::upsert_generation_and_rebuild(&pool, ActiveArtifactGenerationInput {
        run_id, artifact_id: review_artifact.id, contract_id: review_artifact.contract_id.clone(),
        canonical_path: review_artifact.name.clone(), raw_path: review_artifact.file_path.clone(),
        raw_status: "needs_code_fixes".into(), generation_id: format!("test-review-summary:{}", review_artifact.id),
        source_stage_execution_id: Some(completed_review_stage.id.to_string()),
        output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
        ..crate::test_records::artifact_generation()
    }).await.unwrap();
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(updated.current_state.as_deref(), Some("state_10_implementation_refined"), "review-owned needs_code_fixes must return to implementation refine even when code_writer self-assessment has zero blocking tasks");
    assert_ne!(updated.current_state.as_deref(), Some("state_11_manual_release"), "review-owned blockers must never be presented as manual release approval");
}

#[tokio::test]
async fn implementation_loop_budget_exhaustion_still_allows_complete_exit() {
    use domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID;
    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let (run_id, artifact_root) = seed_chainworks_transition_run(&pool, &tmp, "state_8_implementation_continued", None).await;
    let started_at = Utc::now();
    for iteration in 1..=10 {
        let mut s = make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
        s.stage_id = "state_8_implementation_continued".into();
        s.label = "Implementation continued until code-owned work is resolved".into();
        s.iteration = iteration;
        s.started_at = started_at + chrono::Duration::milliseconds(iteration as i64);
        s.completed_at = Some(s.started_at);
        stages::insert(&pool, &s).await.unwrap();
    }
    let active_raw = wt_assessment_json(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID, true, true, serde_json::json!([]), vec![], vec!["proposal-053 gate passed"]);
    wt_write_and_activate_assessment(&pool, run_id, "state_8_implementation_continued", &artifact_root.join("implementation/self-assessment.json"), &active_raw, &active_raw).await;
    test_orchestrator(&pool).advance_run(run_id).await.unwrap();
    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!((updated.current_state.as_deref(), updated.status), (Some("state_9_implementation_reviewed"), RunStatus::Running), "exhausted implementation loop must still exit when the active self-assessment is complete");
}

/// R7 bar: daemon-vs-Swift behavioral diff harness against golden_swift_report.json.
#[tokio::test]
async fn test_daemon_vs_swift_report_behavioral_parity() {
    use db::repos::artifacts;
    use domain::artifact::Artifact;
    use domain::stage::StageSettlementKind;

    let golden_raw = std::fs::read_to_string(format!("{}/tests/fixtures/golden_swift_report.json", env!("CARGO_MANIFEST_DIR"))).expect("golden swift report fixture must exist");
    let golden: serde_json::Value = serde_json::from_str(&golden_raw).expect("golden snapshot must be valid JSON");
    let pool = test_pool().await;
    let (idea_id, run_id, now) = (IdeaId::new(), RunId::new(), Utc::now());
    seed_idea_and_run(&pool, idea_id, run_id, RunStatus::Running).await;
    let golden_stages = golden["stages"].as_array().unwrap();
    for stage_def in golden_stages {
        let se_id = StageExecutionId::new();
        stages::insert(&pool, &StageExecution {
            id: se_id, stage_id: stage_def["stage_id"].as_str().unwrap().to_string(),
            label: stage_def["label"].as_str().unwrap().to_string(), started_at: now, ..crate::test_records::test_stage(run_id)
        }).await.unwrap();
        stages::settle(&pool, se_id, StageSettlementKind::Completed, now).await.unwrap();
    }
    let golden_artifacts = golden["artifacts"].as_array().unwrap();
    for art_def in golden_artifacts {
        let name = art_def["name"].as_str().unwrap();
        artifacts::insert(&pool, &Artifact {
            stage_id: art_def["stage_id"].as_str().unwrap().to_string(), agent_id: "claude".to_string(),
            name: name.to_string(), contract_id: art_def["contract_id"].as_str().unwrap().to_string(),
            file_path: format!("/tmp/parity/{name}"), provider: "claude".to_string(), created_at: now,
            ..crate::test_records::test_artifact(run_id)
        }).await.unwrap();
    }
    runs::mark_completed(&pool, run_id, now).await.unwrap();
    db::repos::projections::rebuild_all_for_run(&pool, run_id).await.unwrap();
    let daemon_run = db::repos::projections::find_run_projection(&pool, &run_id.to_string()).await.unwrap().expect("run must exist");
    let daemon_stages = db::repos::projections::list_stages_projection(&pool, &run_id.to_string()).await.unwrap();
    let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();
    assert_eq!(
        (daemon_run.status.as_str(), daemon_run.total_stages, daemon_run.completed_stages, daemon_run.failed_stages),
        (golden["run_status"].as_str().unwrap(), golden["total_stages"].as_i64().unwrap(), golden["completed_stages"].as_i64().unwrap(), golden["failed_stages"].as_i64().unwrap()),
        "run projection mismatch vs Swift golden snapshot"
    );
    for gs in golden_stages {
        let sid = gs["stage_id"].as_str().unwrap();
        let ds = daemon_stages.iter().find(|s| s.stage_id == sid).unwrap_or_else(|| panic!("daemon missing stage {sid} that Swift produced"));
        assert_eq!((ds.status.as_str(), ds.attempt_number), (gs["status"].as_str().unwrap(), gs["attempt_number"].as_i64().unwrap()), "stage {sid} mismatch");
    }
    for ga in golden_artifacts {
        let name = ga["name"].as_str().unwrap();
        let da = daemon_artifacts.iter().find(|a| a.name == name).unwrap_or_else(|| panic!("daemon missing artifact {name} that Swift produced"));
        assert_eq!((da.contract_id.as_str(), da.stage_id.as_str()), (ga["contract_id"].as_str().unwrap(), ga["stage_id"].as_str().unwrap()), "artifact {name} mismatch");
    }
    assert_eq!((daemon_stages.len(), daemon_artifacts.len()), (golden_stages.len(), golden_artifacts.len()), "non-regression violation: stage/artifact count mismatch");
}
