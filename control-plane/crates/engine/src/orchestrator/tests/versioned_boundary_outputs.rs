#![cfg(test)]

use super::*;

async fn claim_agent_output(
    pool: &sqlx::SqlitePool,
    run: RunId,
    stage: StageExecutionId,
    output: &str,
    generation: i64,
) -> String {
    let agent = AgentExecutionId::new().to_string();
    let state: String = sqlx::query_scalar("SELECT stage_id FROM stage_executions WHERE id=?")
        .bind(stage.to_string())
        .fetch_one(pool)
        .await
        .unwrap();
    runs::update_current_state(pool, run, &state).await.unwrap();
    runs::update_status(pool, run, RunStatus::Running)
        .await
        .unwrap();
    stages::update_status(pool, stage, StageStatus::Running)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at) VALUES(?,?,'lead_orchestrator','fixture','running',?)")
        .bind(&agent).bind(stage.to_string()).bind(Utc::now().to_rfc3339()).execute(pool).await.unwrap();
    let payload = serde_json::json!({
        "task_name":output, "agent_id":"lead_orchestrator", "stage_execution_id":stage,
        "task_inputs": [], "task_outputs":[output], "workflow_data_plane":"forge_api_v1",
        "workflow_output_generation":generation, "workflow_output_execution":agent,
        "p058_claimed":{"agent_execution_id":agent}
    });
    let now = Utc::now();
    work_items::enqueue(
        pool,
        &WorkItem {
            id: agent.clone(),
            kind: WorkItemKind::InvokeAgent,
            status: WorkItemStatus::Running,
            run_id: Some(run),
            stage_id: Some(state),
            payload_json: payload.to_string(),
            created_at: now,
            scheduled_at: now,
            attempt_count: 1,
            last_error: None,
        },
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO artifact_source_generation_claims
        (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
        VALUES (?1,?2,?2,?3,?3,?4,?4)")
        .bind(run.to_string()).bind(stage.to_string()).bind(&agent).bind(now.to_rfc3339()).execute(pool).await.unwrap();
    agent
}

#[tokio::test]
async fn p117_boundary_approval_uses_exact_versions_without_workflow_files() {
    use db::repos::workflow_outputs::{self, CommitOutputs};

    let pool = test_pool().await;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(16),
        WorkQueue::new(pool.clone()),
    );
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("unusable-artifact-root");
    std::fs::write(&root, b"sentinel").unwrap();
    let mut run = test_run(RunId::new());
    run.artifact_root = root.to_str().unwrap().into();
    run.chainworks_meta_root = Some(run.artifact_root.clone());
    set_snapshot_quartet(
        &mut run,
        r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#,
        "{}",
    );
    ideas::insert(&pool, &test_idea(run.idea_id)).await.unwrap();
    runs::insert(&pool, &run).await.unwrap();
    let mut plan = test_plan();
    plan.versioned_outputs = true;
    let source = StageExecutionId::new();
    let evaluating = StageExecutionId::new();
    let gate = StageExecutionId::new();
    let seed_stage = StageExecutionId::new();
    for (stage_id, state) in [
        (source, "state_9_quality_gate_blocker_assessed"),
        (evaluating, "state_9_quality_gate_boundary_evaluated"),
        (gate, "state_9_blocker_boundary_approval"),
        (seed_stage, "state_9_followup_proposal_seeded"),
    ] {
        sqlx::query("INSERT INTO stage_executions (id,run_id,stage_id,label,status,started_at) VALUES (?,?,?,?,'pending',?)")
            .bind(stage_id.to_string()).bind(run.id.to_string()).bind(state).bind(state)
            .bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    }
    let producing_agent =
        claim_agent_output(&pool, run.id, source, "quality_gate_blocker_assessment", 0).await;
    let assessment = serde_json::json!({
        "schema_version": "quality_gate_blocker_assessment_v1", "blockers": [{
            "id":"remote", "summary":"Remote quality gate needs operator access",
            "blocker_signature_id":"external-gate", "evidence_fingerprint":"fingerprint",
            "source_artifact_generation_id":"source-evidence", "observed_after_stage_execution_id":source,
            "observed_after_agent_execution_id":producing_agent, "owner_class":"external_evidence",
            "blocker_class":"remote_environment_required", "evidence_freshness":"fresh",
            "severity":"hard", "release_blocking":true, "allowed_workflow_routes":["human_boundary_approval"],
            "forbidden_routes":[], "gate_command":"check", "evidence_refs":["remote-evidence"]
        }]
    });
    workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run.id,
            stage_execution_id: &source.to_string(),
            agent_execution_id: Some(&producing_agent),
            expected_generation: 0,
            idempotency_key: "assessment",
            inputs: &[],
            outputs: &std::collections::BTreeMap::from([(
                "quality_gate_blocker_assessment".into(),
                assessment.to_string(),
            )]),
        },
    )
    .await
    .unwrap();
    let stage = stages::find_by_id(&pool, evaluating)
        .await
        .unwrap()
        .unwrap();
    runs::update_current_state(&pool, run.id, &stage.stage_id)
        .await
        .unwrap();
    orchestrator
        .execute_quality_gate_boundary_evaluator(run.id, &run, &stage, &plan)
        .await
        .unwrap();
    let head = workflow_outputs::current_generation(&pool, run.id)
        .await
        .unwrap();
    let status = workflow_outputs::read_at(&pool, run.id, "blocker_boundary_status", head)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.stage_execution_id, evaluating.to_string());
    assert!(status.agent_execution_id.is_none());
    let readback = artifact_contracts::p094_readback_json(&pool, run.id)
        .await
        .unwrap();
    assert_eq!(
        readback["blocker_boundary_status"]["status"],
        "awaiting_human_boundary_approval"
    );
    assert_eq!(
        readback["blocker_boundary_status"]["assessment_generation_id"],
        "1"
    );
    assert_eq!(
        readback["blocker_boundary_status"]["active_index_summary"]["status"],
        "awaiting_human_boundary_approval"
    );
    assert_eq!(
        readback["blocker_boundary_approval_request"]["blocker_boundary_status_sha256"],
        status.sha256
    );
    assert_eq!(
        readback["blocker_boundary_approval_request"]["blocker_boundary_status_generation_id"],
        status.generation.to_string()
    );
    assert_eq!(
        stages::find_by_id(&pool, evaluating)
            .await
            .unwrap()
            .unwrap()
            .status,
        StageStatus::Completed
    );
    orchestrator
        .execute_quality_gate_boundary_evaluator(run.id, &run, &stage, &plan)
        .await
        .unwrap();
    assert_eq!(
        workflow_outputs::current_generation(&pool, run.id)
            .await
            .unwrap(),
        head
    );
    let replayed = workflow_outputs::read_at(&pool, run.id, "blocker_boundary_status", head)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replayed.generation, status.generation);
    assert_eq!(replayed.sha256, status.sha256);
    assert_eq!(replayed.content, status.content);
    // A conflicting publication cannot be treated as a completed replay while
    // the stage is active, even if an old status row exists under the key.
    stages::update_status(&pool, evaluating, StageStatus::Running)
        .await
        .unwrap();
    let conflict = orchestrator
        .execute_quality_gate_boundary_evaluator(run.id, &run, &stage, &plan)
        .await
        .expect_err("an active evaluator must retain its conflicting publication error");
    assert!(matches!(
        conflict.downcast_ref::<workflow_outputs::OutputError>(),
        Some(workflow_outputs::OutputError::IdempotencyConflict)
    ));
    assert_eq!(
        workflow_outputs::current_generation(&pool, run.id)
            .await
            .unwrap(),
        head
    );
    stages::update_status(&pool, evaluating, StageStatus::Completed)
        .await
        .unwrap();
    assert_eq!(
        work_items::list_by_run(&pool, run.id)
            .await
            .unwrap()
            .iter()
            .filter(|item| item.kind == WorkItemKind::AdvanceRun)
            .count(),
        1
    );

    let gate = stages::find_by_id(&pool, gate).await.unwrap().unwrap();
    runs::update_current_state(&pool, run.id, &gate.stage_id)
        .await
        .unwrap();
    sqlx::query("CREATE TRIGGER reject_test_boundary_link BEFORE INSERT ON approvals BEGIN SELECT RAISE(ABORT,'approval failure'); END")
        .execute(&pool).await.unwrap();
    assert!(orchestrator
        .enter_manual_gate(&run, &gate, &plan)
        .await
        .is_err());
    assert_eq!(
        workflow_outputs::current_generation(&pool, run.id)
            .await
            .unwrap(),
        head
    );
    assert!(approvals::list_by_run(&pool, run.id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        stages::find_by_id(&pool, gate.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        StageStatus::Pending
    );
    sqlx::query("DROP TRIGGER reject_test_boundary_link")
        .execute(&pool)
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        orchestrator.enter_manual_gate(&run, &gate, &plan),
        orchestrator.enter_manual_gate(&run, &gate, &plan),
    );
    a.unwrap();
    b.unwrap();
    let requested = approvals::list_by_run(&pool, run.id).await.unwrap();
    assert_eq!(requested.len(), 1);
    let operator_state = artifact_contracts::find_run_state_projection(&pool, run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(operator_state.run_state_json["status"], "waiting_approval");
    let view = artifact_contracts::p094_readback_json(&pool, run.id)
        .await
        .unwrap();
    assert_eq!(
        view["blocker_boundary_approval_request"]["approval_id"],
        requested[0].id.to_string()
    );
    assert_eq!(
        view["blocker_boundary_approval_request"]["source_request_generation"],
        status.generation
    );
    assert_eq!(
        view["blocker_boundary_approval_request"]["blocker_boundary_status_sha256"],
        status.sha256
    );
    assert_eq!(
        view["blocker_boundary_approval_request"]["source_stage_execution_id"],
        gate.id.to_string()
    );
    assert_eq!(
        stages::find_by_id(&pool, gate.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        StageStatus::WaitingApproval
    );
    let linked_head = workflow_outputs::current_generation(&pool, run.id)
        .await
        .unwrap();
    assert_eq!(linked_head, head + 1);
    let linked = workflow_outputs::read_at(
        &pool,
        run.id,
        "blocker_boundary_approval_request",
        linked_head,
    )
    .await
    .unwrap()
    .unwrap();
    orchestrator
        .enter_manual_gate(&run, &gate, &plan)
        .await
        .unwrap();
    assert_eq!(
        approvals::list_by_run(&pool, run.id).await.unwrap().len(),
        1
    );
    assert_eq!(
        workflow_outputs::current_generation(&pool, run.id)
            .await
            .unwrap(),
        linked_head
    );
    let repeated = workflow_outputs::read_at(
        &pool,
        run.id,
        "blocker_boundary_approval_request",
        linked_head,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(repeated.generation, linked.generation);
    assert_eq!(repeated.sha256, linked.sha256);
    assert_eq!(repeated.content, linked.content);
    let seed_agent = claim_agent_output(
        &pool,
        run.id,
        seed_stage,
        "followup_proposal_seed",
        linked_head,
    )
    .await;
    let seed = serde_json::json!({"schema_version":"followup_proposal_seed_v1", "title":"Remote evidence", "problem":"Evidence is pending", "proposed_scope":"Collect evidence"});
    workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run.id,
            stage_execution_id: &seed_stage.to_string(),
            agent_execution_id: Some(&seed_agent),
            expected_generation: linked_head,
            idempotency_key: "seed",
            inputs: &["blocker_boundary_status".into()],
            outputs: &std::collections::BTreeMap::from([(
                "followup_proposal_seed".into(),
                seed.to_string(),
            )]),
        },
    )
    .await
    .unwrap();
    let view = artifact_contracts::p094_readback_json(&pool, run.id)
        .await
        .unwrap();
    assert_eq!(
        view["followup_proposal_seeds"][0]["title"],
        "Remote evidence"
    );
    assert_eq!(
        view["followup_proposal_seeds"][0]["source_agent_execution_id"],
        seed_agent
    );
    assert_eq!(std::fs::read(root).unwrap(), b"sentinel");
}

#[tokio::test]
async fn p117_boundary_missing_assessment_ignores_a_legacy_passing_file() {
    let pool = test_pool().await;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(8),
        WorkQueue::new(pool.clone()),
    );
    let temp = tempfile::tempdir().unwrap();
    let mut run = test_run(RunId::new());
    run.workspace_root = temp.path().to_str().unwrap().into();
    run.artifact_root = run.workspace_root.clone();
    run.chainworks_meta_root = Some(run.workspace_root.clone());
    run.current_state = Some("evaluate".into());
    set_snapshot_quartet(
        &mut run,
        r#"{"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#,
        "{}",
    );
    ideas::insert(&pool, &test_idea(run.idea_id)).await.unwrap();
    runs::insert(&pool, &run).await.unwrap();
    let path = temp.path().join("old-assessment.json");
    std::fs::write(
        &path,
        r#"{"schema_version":"quality_gate_blocker_assessment_v1","blockers":[]}"#,
    )
    .unwrap();
    artifact_contracts::upsert_verified_generation_and_rebuild(
        &pool,
        domain::artifact_contracts::ActiveArtifactGenerationInput {
            run_id: run.id,
            artifact_id: ArtifactId::new(),
            contract_id: "quality_gate_blocker_assessment_v1".into(),
            canonical_path: path.to_str().unwrap().to_owned(),
            raw_path: path.to_str().unwrap().to_owned(),
            raw_status: "accepted".into(),
            generation_id: "old-file".into(),
            source_agent_execution_id: None,
            source_stage_execution_id: None,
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
    let stage = StageExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES(?,?,'evaluate','Evaluate','running',?)")
        .bind(stage.to_string()).bind(run.id.to_string()).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    let stage = stages::find_by_id(&pool, stage).await.unwrap().unwrap();
    let mut plan = test_plan();
    plan.versioned_outputs = true;
    orchestrator
        .execute_quality_gate_boundary_evaluator(run.id, &run, &stage, &plan)
        .await
        .unwrap();
    let view = artifact_contracts::p094_readback_json(&pool, run.id)
        .await
        .unwrap();
    assert!(view["quality_gate_blocker_assessment"].is_null());
    assert_eq!(
        view["blocker_boundary_status"]["status"],
        "output_settlement_required"
    );
    assert!(view["blocker_boundary_approval_request"].is_null());
}
