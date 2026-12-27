#![cfg(test)]

use super::*;

async fn claim_agent_output(
    pool: &sqlx::PgPool,
    run: RunId,
    stage: StageExecutionId,
    output: &str,
    generation: i64,
) -> String {
    let agent = AgentExecutionId::new().to_string();
    let state: String = sqlx::query_scalar("SELECT stage_id FROM stage_executions WHERE id=$1")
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
    sqlx::query("INSERT INTO agent_executions(id,stage_execution_id,agent_id,provider,status,started_at,owner_kind,owner_id) VALUES($1,$2,'lead_orchestrator','fixture','running',$3,'stage_execution',$2)")
        .bind(&agent).bind(stage.to_string()).bind(Utc::now().to_rfc3339()).execute(pool).await.unwrap();
    let payload = serde_json::json!({
        "task_name":output, "agent_id":"lead_orchestrator", "stage_execution_id":stage,
        "task_inputs": [], "task_outputs":[output], "workflow_data_plane":"forge_api_v1",
        "workflow_output_generation":generation, "workflow_output_execution":agent,
        "p058_claimed":{"agent_execution_id":agent}
    });
    let now = Utc::now();
    // Seed a previously claimed execution at the boundary. Runtime
    // enqueue accepts only fresh, unclaimed attempts.
    let mut tx = pool.begin().await.unwrap();
    work_items::enqueue_tx(
        &mut tx,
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
    tx.commit().await.unwrap();
    sqlx::query("INSERT INTO artifact_source_generation_claims
        (run_id,owner_id,stage_execution_id,agent_execution_id,source_work_item_id,created_at,updated_at)
        VALUES ($1,$2,$2,$3,$3,$4,$4)")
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
        r#"{"initial_state":"state_9_quality_gate_blocker_assessed","states":{"state_9_quality_gate_blocker_assessed":{"owner":"lead_orchestrator","run":{"sequence":[]}}},"workflow":{"execution":{"artifact_transport":"versioned_api"}}}"#,
        r#"{"agents":[{"id":"lead_orchestrator"}]}"#,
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
        sqlx::query("INSERT INTO stage_executions (id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,$3,$4,'pending',$5)")
            .bind(stage_id.to_string()).bind(run.id.to_string()).bind(state).bind(state)
            .bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    }
    workflow_outputs::commit(
        &pool,
        &CommitOutputs {
            run_id: run.id,
            stage_execution_id: &source.to_string(),
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: "existing-proposal",
            inputs: &[],
            outputs: &std::collections::BTreeMap::from([(
                "proposal_current".into(),
                "This is the proposal, not the linked question".into(),
            )]),
        },
    )
    .await
    .unwrap();
    let producing_agent =
        claim_agent_output(&pool, run.id, source, "quality_gate_blocker_assessment", 1).await;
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
            expected_generation: 1,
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
        "2"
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
    let reject_test_boundary_link=crate::pg_fixture::WriteProbe::install(&pool,"publication_guards","INSERT",
        "NEW.relation='control_approvals'","RAISE EXCEPTION 'approval failure'").await.unwrap();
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
    reject_test_boundary_link.remove()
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
    let published = db::repos::human_files::list(
        &pool,
        &db::repos::review_source_access::Recipient::Principal {
            run_id: run.id,
            principal_id: "operator".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        published.len(),
        1,
        "the accepted linked request must appear exactly once after concurrent gate entry"
    );
    assert_eq!(
        published[0].approval_id.as_deref(),
        Some(requested[0].id.to_string().as_str())
    );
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
    let reader = db::repos::review_source_access::Recipient::Principal {
        run_id: run.id,
        principal_id: "operator".into(),
    };
    let material = db::repos::human_files::open(&pool, &reader, &requested[0].id.to_string(), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(material.metadata.version_id, published[0].version_id);
    assert_eq!(material.metadata.sha256, linked.sha256);
    assert_eq!(
        material.content_text.as_deref(),
        Some(linked.content.as_str())
    );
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
    boundary_assessment_with_legacy_file(false).await;
}

#[tokio::test]
async fn p117_required_read_outage_preserves_exact_generation_and_blocks_boundary() {
    boundary_assessment_with_legacy_file(true).await;
}

async fn boundary_assessment_with_legacy_file(outage: bool) {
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
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'evaluate','Evaluate','running',$3)")
        .bind(stage.to_string()).bind(run.id.to_string()).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    let stage = stages::find_by_id(&pool, stage).await.unwrap().unwrap();
    let mut plan = test_plan();
    plan.versioned_outputs = true;
    if outage {
        use db::repos::workflow_outputs::{self, CommitOutputs};
        let name = "quality_gate_blocker_assessment";
        let source = StageExecutionId::new();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'source','Source','running',$3)")
            .bind(source.to_string()).bind(run.id.to_string()).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
        for base in 0..4 {
            let agent = claim_agent_output(&pool, run.id, source, name, base).await;
            let content = serde_json::json!({"schema_version":"quality_gate_blocker_assessment_v1", "blockers":[], "revision":base+1}).to_string();
            workflow_outputs::commit(&pool, &CommitOutputs {
                run_id:run.id, stage_execution_id:&source.to_string(), agent_execution_id:Some(&agent),
                expected_generation:base, idempotency_key:&format!("review-{base}"), inputs:&[],
                outputs:&std::collections::BTreeMap::from([(name.into(),content)]),
            }).await.unwrap();
        }
        runs::update_current_state(&pool, run.id, "evaluate").await.unwrap();
        let accepted = workflow_outputs::read_at(&pool,run.id,name,4).await.unwrap().unwrap();
        assert_eq!(accepted.generation,4);
        let counts = || async {
            sqlx::query_as::<_, (i64,i64,i64)>("SELECT (SELECT COUNT(*) FROM work_items WHERE run_id=$1), (SELECT COUNT(*) FROM agent_executions WHERE stage_execution_id IN (SELECT id FROM stage_executions WHERE run_id=$1)), (SELECT COUNT(*) FROM stage_executions WHERE run_id=$1)")
                .bind(run.id.to_string()).fetch_one(&pool).await.unwrap()
        };
        let before = counts().await;
        // Preserve the generation, receipt and source metadata. Make only the
        // required object unreadable in this store, never rename a shared view.
        let replace_body = "UPDATE public.workflow_output_objects SET inline_body=encode($1,'hex')
            WHERE store_id=current_setting('chainworks.store_id') AND sha256=$2 AND inline_body IS NOT NULL";
        let damaged = vec![0_u8; accepted.content.len()];
        assert_eq!(sqlx::query(replace_body).bind(&damaged).bind(&accepted.sha256)
            .execute(&pool).await.unwrap().rows_affected(), 1);
        assert!(workflow_outputs::read_at(&pool,run.id,name,4).await.is_err());
        let failure = orchestrator.execute_quality_gate_boundary_evaluator(run.id, &run, &stage, &plan).await.unwrap_err();
        assert!(format!("{failure:#}").contains("workflow output integrity check failed"), "{failure:#}");
        assert_eq!(counts().await,before);
        assert_eq!(runs::find_by_id(&pool,run.id).await.unwrap().unwrap().current_state.as_deref(),Some("evaluate"));
        assert_eq!(stages::find_by_id(&pool,stage.id).await.unwrap().unwrap().status,stage.status);
        assert_eq!(workflow_outputs::current_generation(&pool,run.id).await.unwrap(),4);
        assert_eq!(sqlx::query(replace_body).bind(accepted.content.as_bytes()).bind(&accepted.sha256)
            .execute(&pool).await.unwrap().rows_affected(), 1);
        let recovered = workflow_outputs::read_at(&pool,run.id,name,4).await.unwrap().unwrap();
        assert_eq!((recovered.generation,recovered.sha256,recovered.content,recovered.agent_execution_id),
            (accepted.generation,accepted.sha256,accepted.content,accepted.agent_execution_id));
        assert!(workflow_outputs::read_at(&pool,run.id,"blocker_boundary_status",4).await.unwrap().is_none());
        assert_eq!(std::fs::read_to_string(path).unwrap(),r#"{"schema_version":"quality_gate_blocker_assessment_v1","blockers":[]}"#);
        return;
    }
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

/// The engine itself holds a release while verification is not green. In a
/// versioned run both the assessment it reads and the review it writes are
/// accepted records, and no workflow file appears.
#[tokio::test]
async fn p117_blocked_review_is_synthesized_from_the_exact_accepted_assessment() {
    use db::repos::workflow_outputs::{self, CommitOutputs};

    let pool = test_pool().await;
    let orchestrator = Orchestrator::new(
        pool.clone(),
        crate::event_bus::new_bus(16),
        WorkQueue::new(pool.clone()),
    );
    let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let plan = workflow::compiler::compile(
        repo.join("examples/workflows/workflow.yaml").to_str().unwrap(),
        repo.join("examples/agents/agents.yaml").to_str().unwrap(),
    )
    .unwrap();
    assert!(plan.versioned_outputs);
    let temp = tempfile::tempdir().unwrap();
    let mut run = test_run(RunId::new());
    run.workspace_root = temp.path().to_str().unwrap().into();
    run.artifact_root = temp.path().join("artifacts").to_str().unwrap().into();
    set_snapshot_quartet(&mut run, &plan.workflow_snapshot_json, &plan.catalog_snapshot_json);
    ideas::insert(&pool, &test_idea(run.idea_id)).await.unwrap();
    runs::insert(&pool, &run).await.unwrap();

    let (name, refined) = ("implementation_self_assessment", "state_10_implementation_refined");
    let source = StageExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,$3,'Refined','running',$4)")
        .bind(source.to_string()).bind(run.id.to_string()).bind(refined).bind(Utc::now().to_rfc3339())
        .execute(&pool).await.unwrap();
    let declared: Vec<_> = plan.states[refined]
        .tasks
        .iter()
        .flat_map(|task| build_declared_outputs(task, &plan, &run))
        .filter(|output| output.output_name == name)
        .take(1)
        .collect();
    assert_eq!(declared.len(), 1);
    let agent = claim_agent_output(&pool, run.id, source, name, 0).await;
    let assessment = serde_json::json!({
        "contract_id": "implementation_self_assessment_v2",
        "implementation_complete": true, "verification_green": false,
        "remaining_code_tasks": [], "handoff_tasks": [], "known_risks": [],
        "tests_run": ["cargo test: blocked"], "docs_impacted": []
    });
    let (stage_id, outputs) = (
        source.to_string(),
        std::collections::BTreeMap::from([(name.to_owned(), assessment.to_string())]),
    );
    let request = CommitOutputs {
        run_id: run.id, stage_execution_id: &stage_id, agent_execution_id: Some(&agent),
        expected_generation: 0, idempotency_key: "assessment", inputs: &[], outputs: &outputs,
    };
    let prepared = workflow_outputs::prepare(&pool, &request).await.unwrap();
    let mut tx = db::writer::begin_repository_transaction(&pool, "workflow_outputs.commit").await.unwrap();
    let generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await.unwrap();
    crate::workflow_records::index_accepted(&mut tx, &request, generation, &declared).await.unwrap();
    tx.commit().await.unwrap();

    let review = StageExecutionId::new();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'state_9_implementation_reviewed','Review','running',$3)")
        .bind(review.to_string()).bind(run.id.to_string()).bind(Utc::now().to_rfc3339()).execute(&pool).await.unwrap();
    let stage = stages::find_by_id(&pool, review).await.unwrap().unwrap();
    let state = &plan.states["state_9_implementation_reviewed"];
    assert!(orchestrator
        .synthesize_blocked_implementation_review_if_needed(run.id, &stage, state, &plan, &run)
        .await
        .unwrap());

    let output = "implementation_review_summary";
    let artifact = artifacts::list_by_run(&pool, run.id)
        .await
        .unwrap()
        .into_iter()
        .find(|artifact| artifact.name == output)
        .expect("engine review is indexed");
    assert_eq!(
        artifact.file_path,
        format!("chainworks://runs/{}/workflow-outputs/{}/{output}", run.id, generation + 1)
    );
    let record = workflow_outputs::read_artifact_uri(&pool, run.id, &artifact.file_path).await.unwrap();
    let body: serde_json::Value = serde_json::from_str(&record.content).unwrap();
    assert_eq!(body["status"], "release_evidence_blocked");
    assert_eq!(body["implementation_self_assessment_status"], "blocked");
    assert_eq!(body["tests_run"], assessment["tests_run"]);
    assert_eq!(record.agent_execution_id, None);
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0, "no workflow file or directory");
}

#[tokio::test]
async fn p117_only_the_finalizer_run_report_is_published_for_humans() -> anyhow::Result<()> {
    use db::repos::{
        human_files,
        review_source_access::Recipient,
        workflow_outputs::{self, CommitOutputs},
    };
    use std::collections::BTreeMap;
    let pool = test_pool().await;
    let run = test_run(RunId::new());
    ideas::insert(&pool, &test_idea(run.idea_id)).await?;
    runs::insert(&pool, &run).await?;
    let reader = Recipient::Principal {
        run_id: run.id,
        principal_id: "operator".into(),
    };
    let mut generation = 0;
    for (state, task, expected) in [
        ("review", "internal_summary", 0),
        (
            "state_12_workflow_complete",
            "finalize_run_and_produce_receipts",
            1,
        ),
    ] {
        let stage = StageExecutionId::new();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,$3,$4,'running',$5)").bind(stage.to_string()).bind(run.id.to_string()).bind(state).bind(state).bind(Utc::now().to_rfc3339()).execute(&pool).await?;
        let agent = claim_agent_output(&pool, run.id, stage, "run_report", generation).await;
        sqlx::query(
            "UPDATE work_items SET payload_json=(payload_json::jsonb||jsonb_build_object('task_name',$1::text))::text WHERE id=$2",
        )
        .bind(task)
        .bind(&agent)
        .execute(&pool)
        .await?;
        let stage = stage.to_string();
        let values = BTreeMap::from([("run_report".into(), format!("{{\"report\":\"{task}\"}}"))]);
        let req = CommitOutputs {
            run_id: run.id,
            stage_execution_id: &stage,
            agent_execution_id: Some(&agent),
            expected_generation: generation,
            idempotency_key: task,
            inputs: &[],
            outputs: &values,
        };
        workflow_outputs::submit(&pool, &req).await?;
        let prepared = workflow_outputs::prepare(&pool, &req).await?;
        let mut tx = pool.begin().await?;
        generation = workflow_outputs::commit_prepared_tx(&mut tx, &prepared).await?;
        crate::workflow_records::index_accepted(&mut tx, &req, generation, &[]).await?;
        tx.commit().await?;
        let rows = human_files::list(&pool, &reader).await?;
        assert_eq!(
            rows.len(),
            expected,
            "publication authority must match the finalizer contract"
        );
        if expected > 0 {
            assert_eq!(
                human_files::open(&pool, &reader, &rows[0].version_id, true)
                    .await?
                    .unwrap()
                    .content_text
                    .as_deref(),
                Some(values["run_report"].as_str())
            );
        }
    }
    Ok(())
}
