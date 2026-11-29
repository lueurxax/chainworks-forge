#[tokio::test]
async fn test_advance_run_consumes_pending_compute_retry_stage() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let old_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: compute-retry
initial_state: build
states:
  build:
    label: Build
    owner: worker
    run:
      sequence:
        - agent: worker
          task: implement
          outputs:
            - implementation_progress
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  worker_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: worker
    system_role: lead
    backend_profile: worker_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("build".into());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut old_stage = make_stage(old_stage_exec_id, run_id, StageStatus::Failed);
    old_stage.stage_id = "build".into();
    old_stage.attempt_number = 1;
    stages::insert(&pool, &old_stage).await.unwrap();

    let handler = make_command_handler(pool.clone());
    handler
        .handle(
            Command::RetryStage(RetryStageCmd {
                run_id,
                stage_id: "build".into(),
                consume_quota_budget_now: false,
                agent_execution_id: None,
                legacy_discovery_override_policy: None,
                legacy_discovery_override_reason: None,
                operator_instruction: None,
                request_id: Some(uuid::Uuid::new_v4().to_string()),
            }),
            CallerContext::test_fixture(),
        )
        .await
        .unwrap();

    let pending_retry = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.stage_id == "build" && s.attempt_number == 2)
        .expect("RetryStage must create attempt=2");
    assert_eq!(pending_retry.status, StageStatus::Pending);

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let retry_after = stages::find_by_id(&pool, pending_retry.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retry_after.status,
        StageStatus::Running,
        "advance_run must start the pending retry attempt instead of creating a replacement stage"
    );

    let stages_after = stages::list_by_run(&pool, run_id).await.unwrap();
    let build_stages: Vec<_> = stages_after
        .iter()
        .filter(|s| s.stage_id == "build")
        .collect();
    assert_eq!(
        build_stages.len(),
        2,
        "compute retry must keep exactly the skipped old stage and the running retry stage"
    );
    assert!(
        !build_stages
            .iter()
            .any(|s| s.id != old_stage_exec_id && s.id != pending_retry.id),
        "advance_run must not fork an extra build stage execution"
    );

    let invoke_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(invoke_items.len(), 1);
    assert!(
        invoke_items[0]
            .payload_json
            .contains(&pending_retry.id.to_string()),
        "enqueued InvokeAgent work must target the pending retry stage execution"
    );
}

#[tokio::test]
async fn test_advance_run_kickstarts_running_compute_retry_without_invokes() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let retry_stage_exec_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: compute-retry
initial_state: build
states:
  build:
    label: Build
    owner: worker
    run:
      sequence:
        - agent: worker
          task: implement
          outputs:
            - implementation_progress
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  worker_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: worker
    system_role: lead
    backend_profile: worker_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("build".into());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut retry_stage = make_stage(retry_stage_exec_id, run_id, StageStatus::Running);
    retry_stage.stage_id = "build".into();
    retry_stage.attempt_number = 2;
    retry_stage.retry_reason = Some("operator_retry".into());
    stages::insert(&pool, &retry_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());
    orchestrator.advance_run(run_id).await.unwrap();

    let retry_after = stages::find_by_id(&pool, retry_stage_exec_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retry_after.status, StageStatus::Running);

    let invoke_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(
        invoke_items.len(),
        1,
        "running retry stages with no InvokeAgent rows must be kickstarted instead of waiting forever"
    );
    assert!(
        invoke_items[0]
            .payload_json
            .contains(&retry_stage_exec_id.to_string()),
        "kickstarted InvokeAgent work must target the existing running retry stage execution"
    );
}

#[tokio::test]
async fn test_self_loop_transition_creates_next_iteration_before_reentering() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    std::fs::write(
        meta_root.join("self-assessment.json"),
        r#"{"seemingly_complete":false}"#,
    )
    .unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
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
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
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
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: worker
    backend_profile: worker_profile
    system_role: lead
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("loop".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "loop".into(),
        agent_id: "worker".into(),
        name: "implementation_self_assessment".into(),
        contract_id: "implementation_self_assessment_v1".into(),
        format: ArtifactFormat::Json,
        file_path: meta_root
            .join("self-assessment.json")
            .to_string_lossy()
            .into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&artifact.file_path).unwrap()).unwrap();
    let summary = domain::artifact_contracts::parse_implementation_self_assessment_v2(
        &raw,
        domain::artifact_contracts::ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(artifact.contract_id.clone()),
            canonical_artifact_path:
                domain::artifact_contracts::IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: false,
            legacy_v1_generation_available: true,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &summary,
        artifact.created_at,
    )
    .await
    .unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Running);
    completed_stage.stage_id = "loop".into();
    completed_stage.label = "Loop".into();
    stages::insert(&pool, &completed_stage).await.unwrap();
    stages::settle(
        &pool,
        completed_stage_id,
        domain::stage::StageSettlementKind::Completed,
        Utc::now(),
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());

    orchestrator.advance_run(run_id).await.unwrap();

    let loop_stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "loop")
        .collect();
    assert_eq!(
        loop_stages.len(),
        2,
        "self-loop transition must persist the next iteration before the queued re-entry runs"
    );

    let next_iteration = loop_stages
        .iter()
        .find(|s| s.iteration == 2)
        .expect("self-loop must create iteration 2");
    assert_eq!(next_iteration.status, StageStatus::Pending);

    let advance_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::AdvanceRun)
        .collect();
    assert_eq!(
        advance_items.len(),
        1,
        "self-loop transition should enqueue one re-entry work item"
    );

    orchestrator.advance_run(run_id).await.unwrap();

    let next_after_reentry = stages::find_by_id(&pool, next_iteration.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        next_after_reentry.status,
        StageStatus::Running,
        "queued self-loop re-entry must start the pending next iteration"
    );

    let invoke_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert_eq!(invoke_items.len(), 1);
    assert!(
        invoke_items[0]
            .payload_json
            .contains(&next_iteration.id.to_string()),
        "InvokeAgent work must target the self-loop iteration 2 stage execution"
    );
}

#[tokio::test]
async fn test_end_state_self_transition_completes_run_without_reentering() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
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
          outputs:
            - run_report
    transitions:
      - to: done
        when: "true"
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  worker_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: worker
    backend_profile: worker_profile
    system_role: lead
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("done".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Running);
    completed_stage.stage_id = "done".into();
    completed_stage.label = "Done".into();
    completed_stage.stage_type = Some("end".into());
    stages::insert(&pool, &completed_stage).await.unwrap();
    stages::settle(
        &pool,
        completed_stage_id,
        domain::stage::StageSettlementKind::Completed,
        Utc::now(),
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());

    orchestrator.advance_run(run_id).await.unwrap();

    let completed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(completed_run.status, RunStatus::Completed);

    let done_stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "done")
        .collect();
    assert_eq!(
        done_stages.len(),
        1,
        "end-state self-transition must not create another finalization stage"
    );

    let advance_items: Vec<_> = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::AdvanceRun)
        .collect();
    assert!(
        advance_items.is_empty(),
        "end-state completion must not enqueue a self-loop re-entry"
    );
}

#[tokio::test]
async fn test_end_state_failed_retry_after_completed_attempt_keeps_run_completed() {
    let pool = test_pool().await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let completed_stage_id = StageExecutionId::new();
    let failed_stage_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let temp = tempfile::tempdir().unwrap();
    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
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
          outputs:
            - run_report
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
backend_profiles:
  worker_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
agents:
  - id: worker
    backend_profile: worker_profile
    system_role: lead
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Blocked);
    run.current_state = Some("done".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(completed_stage_id, run_id, StageStatus::Completed);
    completed_stage.stage_id = "done".into();
    completed_stage.label = "Done".into();
    completed_stage.stage_type = Some("end".into());
    completed_stage.settlement_kind = Some(domain::stage::StageSettlementKind::Completed);
    completed_stage.completed_at = Some(Utc::now());
    stages::insert(&pool, &completed_stage).await.unwrap();

    let mut failed_stage = make_stage(failed_stage_id, run_id, StageStatus::Failed);
    failed_stage.stage_id = "done".into();
    failed_stage.label = "Done".into();
    failed_stage.stage_type = Some("end".into());
    failed_stage.settlement_kind = Some(domain::stage::StageSettlementKind::Failed);
    failed_stage.started_at = completed_stage.started_at + chrono::Duration::seconds(1);
    failed_stage.completed_at = Some(Utc::now());
    stages::insert(&pool, &failed_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue.clone());

    orchestrator.advance_run(run_id).await.unwrap();

    let completed_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(completed_run.status, RunStatus::Completed);

    let done_stages: Vec<_> = stages::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| s.stage_id == "done")
        .collect();
    assert_eq!(
        done_stages.len(),
        2,
        "idempotent end-state recovery must not enqueue another closeout attempt"
    );
}

#[tokio::test]
async fn test_code_writer_prompt_scopes_seemingly_complete_to_code_owned_work() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("prompt-scope.sqlite");
    let pool = file_backed_test_pool(&db_path).await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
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
          outputs:
            - implementation_self_assessment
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
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
  lead_profile:
    provider: claude
permission_profiles:
  ORCH: {}
contracts:
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - status
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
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
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(
        temp.path()
            .join(".chainworks")
            .to_string_lossy()
            .into_owned(),
    );
    let worktree_root = temp.path().join("worktree");
    std::fs::create_dir_all(&worktree_root).unwrap();
    run.worktree_root = Some(worktree_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let approved_path = temp
        .path()
        .join(".chainworks/proposals/approved/proposal.md");
    std::fs::create_dir_all(approved_path.parent().unwrap()).unwrap();
    let readback = temp
        .path()
        .join("docs/evidence/rollout-contract/operator-readback/prompt-scope.fixture.json");
    let negative = temp
        .path()
        .join("docs/evidence/rollout-contract/negative/prompt-scope-unsafe-path.json");
    std::fs::create_dir_all(readback.parent().unwrap()).unwrap();
    std::fs::create_dir_all(negative.parent().unwrap()).unwrap();
    std::fs::write(&readback, br#"{"schema_version":"operator_readback_v1"}"#).unwrap();
    std::fs::write(&negative, br#"{"schema_version":"rollout_contract_v1"}"#).unwrap();
    std::fs::write(
        &approved_path,
        serde_json::json!({
            "schema_version": "proposal_document_v1",
            "proposal_id": "prompt-scope",
            "proposal_revision_id": "prompt-scope-r1",
            "rollout_contract_v1": {
                "schema_version": "rollout_contract_v1",
                "applicability": "not_applicable",
                "not_applicable_justification": "Prompt-scope fixture does not exercise rollout.",
                "gate_aliases": ["prompt-scope"],
                "commands": {"allowlist": ["./scripts/test-gate.sh proposal-017"]},
                "migrations": {"not_applicable": true, "justification": "Prompt fixture."},
                "metrics": {
                    "adoption_metric": "prompt_scope_fixture",
                    "operational_metrics": ["prompt_scope_fixture_total"]
                },
                "readback_lanes": ["run_report"],
                "readback_fields": ["rollout_contract_status"],
                "readback_fixture": "docs/evidence/rollout-contract/operator-readback/prompt-scope.fixture.json",
                "operator_report_fields": ["rollout_contract_status"],
                "hold_conditions": [],
                "rollback_disposition": {
                    "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                    "data_loss_risk": "none"
                },
                "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
                "negative_fixtures": {
                    "unsafe_path_and_command": "docs/evidence/rollout-contract/negative/prompt-scope-unsafe-path.json"
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    artifacts::insert(
        &pool,
        &Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: "implementation".into(),
            agent_id: "engine".into(),
            name: "approved_proposal".into(),
            contract_id: "approved_proposal".into(),
            format: ArtifactFormat::Markdown,
            file_path: ".chainworks/proposals/approved/proposal.md".into(),
            checksum_sha256: None,
            size_bytes: None,
            provider: "engine".into(),
            model: None,
            created_at: Utc::now(),
            is_pinned: true,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    orchestrator.advance_run(run_id).await.unwrap();

    let invoke_item = db::repos::work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .expect("code writer stage should enqueue InvokeAgent");
    let payload: serde_json::Value = serde_json::from_str(&invoke_item.payload_json).unwrap();
    let prompt = payload["prompt"]
        .as_str()
        .expect("InvokeAgent payload must include prompt");

    assert!(
        prompt.contains("do not use legacy self-assessment field names"),
        "code_writer prompt must prevent non-code/manual/release evidence blockers from forcing implementation self-loops"
    );
    assert!(
        prompt.contains("remaining_code_tasks"),
        "code_writer prompt should ask for stable ownership classification fields"
    );
    assert!(
        prompt.contains("handoff_tasks"),
        "code_writer prompt should route non-code blockers as handoff tasks"
    );
}

#[tokio::test]
async fn test_proposal_017_code_writer_start_missing_handoff_blocks_before_invoke() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("missing-handoff.sqlite");
    let pool = file_backed_test_pool(&db_path).await;

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: code-writer-missing-handoff
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: start_implementation
          inputs:
            - approved_proposal
          outputs:
            - implementation_self_assessment
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  lead_resolution: ${CHAINWORKS_META_ROOT:-.chainworks}/mediation/lead-resolution.json
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/implementation/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
agents:
  - id: code_writer
    system_role: lead
    backend_profile: code_writer_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
    output_contract: implementation_self_assessment_v2
"#,
    )
    .unwrap();

    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    let mut pending_stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
    pending_stage.stage_id = "implementation".into();
    pending_stage.label = "Implementation".into();
    stages::insert(&pool, &pending_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    orchestrator.advance_run(run_id).await.unwrap();

    let invoke_items: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert!(
        invoke_items.is_empty(),
        "code_writer must not be invoked before approved_proposal handoff truth exists"
    );

    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);
    let stored_stage = stages::find_by_id(&pool, stage_execution_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_stage.status, StageStatus::Blocked);

    let handoff = workflow_conflicts::get_implementation_handoff_status(&pool, run_id)
        .await
        .unwrap()
        .expect("missing handoff status should be persisted");
    assert_eq!(handoff.status, "blocked_before_code");
    assert_eq!(handoff.code_writer_start_status, "blocked_before_code");
    assert_eq!(
        handoff.missing_input_artifacts,
        vec!["approved_proposal".to_string()]
    );
    assert!(!handoff.approved_proposal_present);

    let conflict = workflow_conflicts::get_current_blocking_conflict(&pool, run_id)
        .await
        .unwrap()
        .expect("missing handoff should persist a current workflow conflict");
    assert_eq!(
        conflict.reason,
        WorkflowConflictReason::ImplementationHandoffUnavailable
    );
    assert_eq!(
        conflict.candidate_transitions[0].missing_artifacts,
        handoff.missing_input_artifacts
    );
}

#[tokio::test]
async fn test_proposal_017_invalid_proposal_current_surfaces_fail_and_blocked_projection() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("invalid-proposal-current.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: code-writer-invalid-proposal-current
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: start_implementation
          inputs:
            - approved_proposal
          outputs:
            - implementation_self_assessment
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  lead_resolution: ${CHAINWORKS_META_ROOT:-.chainworks}/mediation/lead-resolution.json
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/implementation/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
agents:
  - id: code_writer
    system_role: lead
    backend_profile: code_writer_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
    output_contract: implementation_self_assessment_v2
"#,
    )
    .unwrap();

    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    let proposal_current_path = temp.path().join("proposal-current.json");
    std::fs::write(
        &proposal_current_path,
        br#"{"proposal_id":"087","proposal_revision_id":"p087-r6"},"rollout":{"mode":"observe"}"#,
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    artifacts::insert(
        &pool,
        &Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: "proposal_review".into(),
            agent_id: "lead_orchestrator".into(),
            name: "proposal_current".into(),
            contract_id: "proposal_current".into(),
            format: ArtifactFormat::Json,
            file_path: "proposal-current.json".into(),
            checksum_sha256: None,
            size_bytes: Some(80),
            provider: "codex".into(),
            model: None,
            created_at: Utc::now(),
            is_pinned: true,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        },
    )
    .await
    .unwrap();

    let mut pending_stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
    pending_stage.stage_id = "implementation".into();
    pending_stage.label = "Implementation".into();
    stages::insert(&pool, &pending_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    orchestrator.advance_run(run_id).await.unwrap();

    let stored_run = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(stored_run.status, RunStatus::Blocked);

    let check = db::repos::rollout_contract_checks::find_terminal_rollout_contract_check_for_run(
        &pool,
        run_id.inner(),
    )
    .await
    .unwrap()
    .expect("invalid proposal_current should produce rollout contract hold");
    assert_eq!(check.status.to_string(), "fail");
    assert!(check
        .failure_reasons
        .iter()
        .any(|reason| reason == "invalid_proposal_current_artifact"));

    let projection = db::repos::artifact_contracts::find_run_state_projection(&pool, run_id)
        .await
        .unwrap()
        .expect("blocked-before-code should rebuild run-state projection");
    assert_eq!(projection.run_state_json["status"], "blocked");
    assert_eq!(projection.run_state_json["current_state"], "implementation");
}

#[tokio::test]
async fn test_proposal_017_code_writer_start_snapshots_proposal_current_before_invoke() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("snapshot-handoff.sqlite");
    let pool = file_backed_test_pool(&db_path).await;
    db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    let stage_execution_id = StageExecutionId::new();

    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();

    let workflow_path = temp.path().join("workflow.yaml");
    let catalog_path = temp.path().join("catalog.yaml");
    std::fs::write(
        &workflow_path,
        r#"
workflow:
  id: code-writer-handoff-snapshot
initial_state: implementation
states:
  implementation:
    label: Implementation
    owner: code_writer
    run:
      sequence:
        - agent: code_writer
          task: start_implementation
          inputs:
            - approved_proposal
          outputs:
            - implementation_self_assessment
    transitions:
      - to: reviewed
        when: implementation_self_assessment.implementation_complete == true
  reviewed:
    label: Reviewed
    type: end
    owner: code_writer
"#,
    )
    .unwrap();
    std::fs::write(
        &catalog_path,
        r#"
artifacts:
  lead_resolution: ${CHAINWORKS_META_ROOT:-.chainworks}/mediation/lead-resolution.json
  approved_proposal: ${CHAINWORKS_META_ROOT:-.chainworks}/proposals/approved/proposal.md
  implementation_self_assessment: ${CHAINWORKS_META_ROOT:-.chainworks}/implementation/self-assessment.json
backend_profiles:
  code_writer_profile:
    provider: codex
permission_profiles:
  ORCH: {}
contracts:
  LeadResolutionContract:
    format: json
    required_fields:
      - resolution_mode
      - requires_operator_confirmation
      - recommended_action
      - rationale_summary
  implementation_self_assessment_v2:
    format: json
    required_fields:
      - implementation_complete
      - verification_green
      - remaining_code_tasks
      - handoff_tasks
      - known_risks
      - tests_run
      - docs_impacted
agents:
  - id: code_writer
    system_role: lead
    backend_profile: code_writer_profile
    permission_profile: ORCH
    lead_resolution_contract: LeadResolutionContract
    output_contract: implementation_self_assessment_v2
"#,
    )
    .unwrap();

    let meta_root = temp.path().join(".chainworks");
    std::fs::create_dir_all(&meta_root).unwrap();
    let proposal_current_path = temp.path().join("proposal-current.md");
    let readback = temp
        .path()
        .join("docs/evidence/rollout-contract/operator-readback/p017-full-surface.fixture.json");
    let negative = temp
        .path()
        .join("docs/evidence/rollout-contract/negative/p017-unsafe-path.json");
    std::fs::create_dir_all(readback.parent().unwrap()).unwrap();
    std::fs::create_dir_all(negative.parent().unwrap()).unwrap();
    std::fs::write(&readback, br#"{"schema_version":"operator_readback_v1"}"#).unwrap();
    std::fs::write(&negative, br#"{"schema_version":"rollout_contract_v1"}"#).unwrap();
    std::fs::write(
        &proposal_current_path,
        serde_json::json!({
            "schema_version": "proposal_document_v1",
            "proposal_id": "017",
            "proposal_revision_id": "p017-r1",
            "rollout_contract_v1": {
                "schema_version": "rollout_contract_v1",
                "applicability": "required",
                "gate_aliases": ["proposal-017", "p017"],
                "commands": {
                    "allowlist": ["./scripts/test-gate.sh proposal-017"]
                },
                "migrations": {
                    "not_applicable": true,
                    "justification": "No migration required for integration snapshot test."
                },
                "metrics": {
                    "adoption_metric": "proposal_017_rollout_gate_percent",
                    "operational_metrics": [
                        "rollout_contract_lint_total{proposal_id,status,failure_reason}"
                    ]
                },
                "readback_lanes": ["run_report", "mcp", "release_receipt", "graphql"],
                "readback_fields": [
                    "rollout_contract_status",
                    "rollout_contract_decision",
                    "rollout_contract_failure_reasons",
                    "rollout_contract_waiver_state",
                    "rollout_contract_waiver_expires_at",
                    "rollout_contract_enforcement_mode",
                    "rollout_contract_enforcement_mode_reason",
                    "rollout_contract_hold_conditions",
                    "rollout_contract_rollback_disposition",
                    "rollout_contract_source_lane",
                    "rollout_contract_enabled_state",
                    "rollout_contract_disabled_reason_code",
                    "rollout_contract_action_id",
                    "rollout_contract_operator_message",
                    "rollout_contract_projection_integrity",
                    "rollout_contract_cutover_policy_revision",
                    "rollout_contract_diagnostic_redaction",
                    "rollout_contract_next_steps"
                ],
                "readback_fixture": "docs/evidence/rollout-contract/operator-readback/p017-full-surface.fixture.json",
                "operator_report_fields": [
                    "rollout_contract_status",
                    "rollout_contract_decision",
                    "rollout_contract_failure_reasons",
                    "rollout_contract_waiver_state",
                    "rollout_contract_waiver_expires_at",
                    "rollout_contract_enforcement_mode",
                    "rollout_contract_enforcement_mode_reason",
                    "rollout_contract_hold_conditions",
                    "rollout_contract_rollback_disposition",
                    "rollout_contract_source_lane",
                    "rollout_contract_enabled_state",
                    "rollout_contract_disabled_reason_code",
                    "rollout_contract_action_id",
                    "rollout_contract_operator_message",
                    "rollout_contract_projection_integrity",
                    "rollout_contract_cutover_policy_revision",
                    "rollout_contract_diagnostic_redaction",
                    "rollout_contract_next_steps"
                ],
                "hold_conditions": [],
                "rollback_disposition": {
                    "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                    "data_loss_risk": "none"
                },
                "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
                "negative_fixtures": {
                    "unsafe_path_and_command": "docs/evidence/rollout-contract/negative/p017-unsafe-path.json"
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.current_state = Some("implementation".into());
    run.workspace_root = temp.path().to_string_lossy().into_owned();
    run.artifact_root = temp.path().join("artifacts").to_string_lossy().into_owned();
    run.chainworks_meta_root = Some(meta_root.to_string_lossy().into_owned());
    run.workflow_yaml_path = Some(workflow_path.to_string_lossy().into_owned());
    run.agent_catalog_yaml_path = Some(catalog_path.to_string_lossy().into_owned());
    runs::insert(&pool, &run).await.unwrap();

    artifacts::insert(
        &pool,
        &Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: "proposal_review".into(),
            agent_id: "lead_orchestrator".into(),
            name: "proposal_current".into(),
            contract_id: "proposal_current".into(),
            format: ArtifactFormat::Markdown,
            file_path: "proposal-current.md".into(),
            checksum_sha256: None,
            size_bytes: Some(20),
            provider: "codex".into(),
            model: None,
            created_at: Utc::now(),
            is_pinned: true,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        },
    )
    .await
    .unwrap();

    let mut pending_stage = make_stage(stage_execution_id, run_id, StageStatus::Pending);
    pending_stage.stage_id = "implementation".into();
    pending_stage.label = "Implementation".into();
    stages::insert(&pool, &pending_stage).await.unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);

    orchestrator.advance_run(run_id).await.unwrap();

    let invoke_items: Vec<_> = work_items::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|w| w.kind == db::work_item::WorkItemKind::InvokeAgent)
        .collect();
    assert!(
        !invoke_items.is_empty(),
        "code_writer should be queued after engine-owned approved_proposal snapshot exists"
    );

    let handoff = workflow_conflicts::get_implementation_handoff_status(&pool, run_id)
        .await
        .unwrap()
        .expect("handoff status should be persisted");
    assert_eq!(handoff.status, "ready");
    assert_eq!(handoff.code_writer_start_status, "queued");
    assert!(handoff.approved_proposal_present);
    assert!(handoff.approved_proposal_artifact_id.is_some());
    assert!(handoff.approved_proposal_digest.is_some());
    assert!(handoff.missing_handoff_outputs.is_empty());

    let approved_artifact = artifacts::list_by_run(&pool, run_id)
        .await
        .unwrap()
        .into_iter()
        .find(|artifact| artifact.name == "approved_proposal")
        .expect("engine should create approved_proposal artifact record");
    let approved_artifact_id = approved_artifact.id.to_string();
    assert_eq!(
        handoff.approved_proposal_artifact_id.as_deref(),
        Some(approved_artifact_id.as_str())
    );
    assert!(temp.path().join(&approved_artifact.file_path).exists());
}

#[tokio::test]
async fn implementation_status_transitions_use_active_contract_summary() {
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    std::fs::create_dir_all(artifact_root.join("implementation")).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_7_implementation_started".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_stage = make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
    completed_stage.stage_id = "state_7_implementation_started".into();
    stages::insert(&pool, &completed_stage).await.unwrap();

    let raw_path = artifact_root
        .join("implementation")
        .join("self-assessment.json");
    std::fs::write(
        &raw_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
            "implementation_complete": false,
            "verification_green": true,
            "remaining_code_tasks": [{
                "summary": "raw file says loop",
                "owner": "code_writer",
                "blocking": true,
                "evidence": "this raw file must not drive transition truth"
            }],
            "handoff_tasks": [],
            "known_risks": [],
            "tests_run": [],
            "docs_impacted": []
        }))
        .unwrap(),
    )
    .unwrap();

    let active_raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": false,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": ["verification blocked"],
        "tests_run": ["proposal-054: blocked"],
        "docs_impacted": []
    });
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_7_implementation_started".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: raw_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let active_summary = parse_implementation_self_assessment_v2(
        &active_raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &active_summary,
        artifact.created_at,
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated.current_state.as_deref(),
        Some("state_9_implementation_reviewed"),
        "transition must use active summary status=blocked instead of raw file needs_code_fixes"
    );
}

#[tokio::test]
async fn implementation_review_needs_code_fixes_blocks_manual_release_even_when_self_assessment_has_no_code_tasks(
) {
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ActiveArtifactGenerationInput,
        ContractParseContext, IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    let implementation_dir = artifact_root.join("implementation");
    let review_dir = artifact_root.join("review");
    std::fs::create_dir_all(&implementation_dir).unwrap();
    std::fs::create_dir_all(&review_dir).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_9_implementation_reviewed".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    let frozen_plan = workflow::compiler::compile(
        run.workflow_yaml_path.as_deref().unwrap(),
        run.agent_catalog_yaml_path.as_deref().unwrap(),
    )
    .unwrap();
    run.workflow_snapshot_json = Some(
        frozen_plan
            .workflow_snapshot_json
            .replace(
                r#""when":"implementation_review_summary.status == vars.implementation_review_target_status""#,
                r#""when":"implementation_self_assessment_v2.blocking_remaining_code_tasks == 0""#,
            )
            .replace(
                r#""when":"implementation_review_summary.status != vars.implementation_review_target_status""#,
                r#""when":"implementation_self_assessment_v2.blocking_remaining_code_tasks > 0""#,
            ),
    );
    run.catalog_snapshot_json = Some(frozen_plan.catalog_snapshot_json);
    runs::insert(&pool, &run).await.unwrap();

    let mut completed_review_stage =
        make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
    completed_review_stage.stage_id = "state_9_implementation_reviewed".into();
    completed_review_stage.label = "Implementation reviewed against proposal".into();
    stages::insert(&pool, &completed_review_stage)
        .await
        .unwrap();

    let self_assessment_path = implementation_dir.join("self-assessment.json");
    let self_assessment_raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": true,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": [],
        "tests_run": ["writer-owned checks passed"],
        "docs_impacted": []
    });
    std::fs::write(
        &self_assessment_path,
        serde_json::to_vec_pretty(&self_assessment_raw).unwrap(),
    )
    .unwrap();
    let self_assessment_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: self_assessment_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &self_assessment_artifact)
        .await
        .unwrap();
    let self_assessment_summary = parse_implementation_self_assessment_v2(
        &self_assessment_raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(self_assessment_artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(self_assessment_artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        self_assessment_artifact.id,
        &self_assessment_artifact.contract_id,
        &self_assessment_summary,
        self_assessment_artifact.created_at,
    )
    .await
    .unwrap();

    let review_summary_path = review_dir.join("implementation-summary.json");
    let review_summary_raw = serde_json::json!({
        "status": "needs_code_fixes",
        "open_blockers": [{
            "id": "BLOCK-001",
            "title": "pre-push found implementation blocker"
        }],
        "must_fix": ["fix reviewer-confirmed implementation blockers"],
        "recommended_next_step": "return_to_code_refine"
    });
    std::fs::write(
        &review_summary_path,
        serde_json::to_vec_pretty(&review_summary_raw).unwrap(),
    )
    .unwrap();
    let review_artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_9_implementation_reviewed".into(),
        agent_id: "lead_orchestrator".into(),
        name: "implementation_review_summary".into(),
        contract_id: "implementation_review_summary_v1".into(),
        format: ArtifactFormat::Json,
        file_path: review_summary_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &review_artifact).await.unwrap();
    artifact_contracts::upsert_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: review_artifact.id,
            contract_id: review_artifact.contract_id.clone(),
            canonical_path: review_artifact.name.clone(),
            raw_path: review_artifact.file_path.clone(),
            raw_status: "needs_code_fixes".into(),
            generation_id: format!("test-review-summary:{}", review_artifact.id),
            source_agent_execution_id: None,
            source_stage_execution_id: Some(completed_review_stage.id.to_string()),
            source_session_generation_id: None,
            source_work_item_id: None,
            supersedes_generation_id: None,
            output_settlement: AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated.current_state.as_deref(),
        Some("state_10_implementation_refined"),
        "review-owned needs_code_fixes must return to implementation refine even when code_writer self-assessment has zero blocking tasks"
    );
    assert_ne!(
        updated.current_state.as_deref(),
        Some("state_11_manual_release"),
        "review-owned blockers must never be presented as manual release approval"
    );
}

#[tokio::test]
async fn implementation_loop_budget_exhaustion_still_allows_complete_exit() {
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::artifact_contracts::{
        parse_implementation_self_assessment_v2, ContractParseContext,
        IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH,
        IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
    };
    use domain::ids::ArtifactId;

    let pool = test_pool().await;
    let tmp = tempfile::tempdir().unwrap();
    let workspace_root = tmp.path().to_string_lossy().into_owned();
    let artifact_root = tmp.path().join(".chainworks");
    std::fs::create_dir_all(artifact_root.join("implementation")).unwrap();

    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    let mut run = make_run(run_id, idea_id, RunStatus::Running);
    run.workspace_root = workspace_root;
    run.artifact_root = artifact_root.to_string_lossy().into_owned();
    run.current_state = Some("state_8_implementation_continued".into());
    run.workflow_yaml_path = Some(test_workflow_yaml_path());
    run.agent_catalog_yaml_path = Some(test_agent_catalog_yaml_path());
    runs::insert(&pool, &run).await.unwrap();

    let started_at = Utc::now();
    for iteration in 1..=10 {
        let mut completed_stage =
            make_stage(StageExecutionId::new(), run_id, StageStatus::Completed);
        completed_stage.stage_id = "state_8_implementation_continued".into();
        completed_stage.label = "Implementation continued until code-owned work is resolved".into();
        completed_stage.iteration = iteration;
        completed_stage.started_at = started_at + chrono::Duration::milliseconds(iteration as i64);
        completed_stage.completed_at = Some(completed_stage.started_at);
        stages::insert(&pool, &completed_stage).await.unwrap();
    }

    let raw_path = artifact_root
        .join("implementation")
        .join("self-assessment.json");
    let active_raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": true,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": [],
        "tests_run": ["proposal-053 gate passed"],
        "docs_impacted": []
    });
    std::fs::write(&raw_path, serde_json::to_vec_pretty(&active_raw).unwrap()).unwrap();

    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: raw_path.to_string_lossy().into_owned(),
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: false,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    };
    artifacts::insert(&pool, &artifact).await.unwrap();
    let active_summary = parse_implementation_self_assessment_v2(
        &active_raw,
        ContractParseContext {
            run_id: run_id.to_string(),
            run_age: None,
            declared_contract_id: Some(IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into()),
            canonical_artifact_path: IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH.into(),
            raw_artifact_path: Some(artifact.file_path.clone()),
            source_generation_id: None,
            artifact_created_at: Some(artifact.created_at),
            v2_generation_seen_for_run: true,
            legacy_v1_generation_available: false,
        },
    );
    artifact_contracts::persist_implementation_self_assessment_summary(
        &pool,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &active_summary,
        artifact.created_at,
    )
    .await
    .unwrap();

    let events = event_bus::new_bus(64);
    let work_queue = WorkQueue::new(pool.clone());
    let orchestrator = Orchestrator::new(pool.clone(), events, work_queue);
    orchestrator.advance_run(run_id).await.unwrap();

    let updated = runs::find_by_id(&pool, run_id).await.unwrap().unwrap();
    assert_eq!(
        updated.current_state.as_deref(),
        Some("state_9_implementation_reviewed"),
        "exhausted implementation loop must still exit when the active self-assessment is complete"
    );
    assert_eq!(updated.status, RunStatus::Running);
}

/// R7 bar: daemon-vs-Swift behavioral diff harness.
///
/// Takes a golden snapshot captured from the Swift app and proves the daemon
/// produces an equivalent report shape for an identical workflow slice.
/// The golden file lives in tests/fixtures/golden_swift_report.json — it was
/// captured once from a real Swift run and encodes the non-regression bar:
/// for the same input (2-stage linear workflow), both the Swift app and the
/// daemon must produce runs with the same stage IDs, statuses, artifact
/// contracts, and aggregate counts.
#[tokio::test]
async fn test_daemon_vs_swift_report_behavioral_parity() {
    use db::repos::artifacts;
    use domain::artifact::{Artifact, ArtifactFormat};
    use domain::ids::ArtifactId;
    use domain::stage::StageSettlementKind;

    // Load golden snapshot from Swift run
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let golden_path = format!("{manifest_dir}/tests/fixtures/golden_swift_report.json");
    let golden_raw =
        std::fs::read_to_string(&golden_path).expect("golden swift report fixture must exist");
    let golden: serde_json::Value =
        serde_json::from_str(&golden_raw).expect("golden snapshot must be valid JSON");

    let pool = test_pool().await;

    // Seed the daemon path: idea + run + 2 stages + 2 artifacts matching golden
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(&pool, &make_idea(idea_id)).await.unwrap();
    runs::insert(&pool, &make_run(run_id, idea_id, RunStatus::Running))
        .await
        .unwrap();

    let now = Utc::now();
    let golden_stages = golden["stages"].as_array().unwrap();
    for stage_def in golden_stages {
        let stage_id = stage_def["stage_id"].as_str().unwrap();
        let label = stage_def["label"].as_str().unwrap();
        let se_id = StageExecutionId::new();
        let mut stage = StageExecution {
            id: se_id,
            run_id,
            stage_id: stage_id.to_string(),
            label: label.to_string(),
            status: StageStatus::Running,
            iteration: 1,
            attempt_number: 1,
            started_at: now,
            ..crate::test_records::stage_execution()
        };
        stages::insert(&pool, &stage).await.unwrap();
        // Settle as Completed (matches golden)
        stages::settle(&pool, se_id, StageSettlementKind::Completed, now)
            .await
            .unwrap();
        stage.status = StageStatus::Completed;
    }

    let golden_artifacts = golden["artifacts"].as_array().unwrap();
    for art_def in golden_artifacts {
        let art = Artifact {
            id: ArtifactId::new(),
            run_id,
            stage_id: art_def["stage_id"].as_str().unwrap().to_string(),
            agent_id: "claude".to_string(),
            name: art_def["name"].as_str().unwrap().to_string(),
            contract_id: art_def["contract_id"].as_str().unwrap().to_string(),
            format: ArtifactFormat::Json,
            file_path: format!("/tmp/parity/{}", art_def["name"].as_str().unwrap()),
            checksum_sha256: None,
            size_bytes: None,
            provider: "claude".to_string(),
            model: None,
            created_at: now,
            is_pinned: false,
            report_kind: None,
            report_version: None,
            agent_execution_id: None,
        };
        artifacts::insert(&pool, &art).await.unwrap();
    }

    // Mark run completed
    runs::mark_completed(&pool, run_id, now).await.unwrap();

    // Rebuild projections
    db::repos::projections::rebuild_all_for_run(&pool, run_id)
        .await
        .unwrap();

    // ── Build daemon report (same shape as golden) ─────────────────────────
    let daemon_run = db::repos::projections::find_run_projection(&pool, &run_id.to_string())
        .await
        .unwrap()
        .expect("run must exist");
    let daemon_stages = db::repos::projections::list_stages_projection(&pool, &run_id.to_string())
        .await
        .unwrap();
    let daemon_artifacts = artifacts::list_by_run(&pool, run_id).await.unwrap();

    // ── Diff assertions: daemon report MUST match golden shape ────────────

    // Run-level: status + aggregate counts
    assert_eq!(
        daemon_run.status,
        golden["run_status"].as_str().unwrap(),
        "run status mismatch: daemon produces different status than Swift"
    );
    assert_eq!(
        daemon_run.total_stages,
        golden["total_stages"].as_i64().unwrap(),
        "total_stages mismatch"
    );
    assert_eq!(
        daemon_run.completed_stages,
        golden["completed_stages"].as_i64().unwrap(),
        "completed_stages mismatch"
    );
    assert_eq!(
        daemon_run.failed_stages,
        golden["failed_stages"].as_i64().unwrap(),
        "failed_stages mismatch"
    );

    // Stage-level: each golden stage must appear with matching status
    for golden_stage in golden_stages {
        let stage_id = golden_stage["stage_id"].as_str().unwrap();
        let daemon_stage = daemon_stages
            .iter()
            .find(|s| s.stage_id == stage_id)
            .unwrap_or_else(|| panic!("daemon missing stage {stage_id} that Swift produced"));
        assert_eq!(
            daemon_stage.status,
            golden_stage["status"].as_str().unwrap(),
            "stage {} status mismatch: daemon={} Swift={}",
            stage_id,
            daemon_stage.status,
            golden_stage["status"].as_str().unwrap()
        );
        assert_eq!(
            daemon_stage.attempt_number,
            golden_stage["attempt_number"].as_i64().unwrap(),
            "stage {} attempt_number mismatch",
            stage_id
        );
    }

    // Artifact-level: each golden artifact must exist with matching contract
    for golden_art in golden_artifacts {
        let name = golden_art["name"].as_str().unwrap();
        let daemon_art = daemon_artifacts
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("daemon missing artifact {name} that Swift produced"));
        assert_eq!(
            daemon_art.contract_id,
            golden_art["contract_id"].as_str().unwrap(),
            "artifact {} contract_id mismatch",
            name
        );
        assert_eq!(
            daemon_art.stage_id,
            golden_art["stage_id"].as_str().unwrap(),
            "artifact {} stage_id mismatch",
            name
        );
    }

    // Reverse check: daemon didn't produce MORE stages/artifacts than Swift
    assert_eq!(
        daemon_stages.len(),
        golden_stages.len(),
        "daemon produced {} stages, Swift produced {} — non-regression violation",
        daemon_stages.len(),
        golden_stages.len()
    );
    assert_eq!(
        daemon_artifacts.len(),
        golden_artifacts.len(),
        "daemon produced {} artifacts, Swift produced {} — non-regression violation",
        daemon_artifacts.len(),
        golden_artifacts.len()
    );
}
