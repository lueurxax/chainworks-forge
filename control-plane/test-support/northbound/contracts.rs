use chrono::Utc;
use db::repos::{artifact_contracts, ideas, runs, workflow_outputs};
use domain::artifact_contracts::{ActiveArtifactGenerationInput, ArtifactContractOverrideInput};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{ArtifactId, IdeaId, RunId};
use domain::run::{Run, RunStatus};

#[path = "pool.rs"]
mod pool;
pub(crate) use pool::test_pool;

#[path = "../../crates/domain/test-support/records.rs"]
mod test_records;

pub(crate) fn make_run(run_id: RunId, idea_id: IdeaId) -> Run {
    Run {
        id: run_id,
        idea_id,
        status: RunStatus::Ready,
        workflow_id: "wf".into(),
        workflow_title: "Workflow".into(),
        workspace_root: "/tmp/ws".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        current_state: Some("state_10".into()),
        ..test_records::run()
    }
}

pub(crate) async fn seed_p094_boundary_status(
    pool: &sqlx::PgPool,
    run_id: RunId,
    fixture_prefix: &str,
) {
    // The evaluator commits the status and its first request in one generation.
    let status = serde_json::json!({
        "schema_version": "blocker_boundary_status_v1",
        "status": "awaiting_human_boundary_approval",
        "followup_proposal_required": false,
        "has_release_blocking_external_blockers": true,
        "has_no_release_blocking_external_blockers": false,
        "projection_integrity": "valid",
        "primary_owner_class": "external_evidence",
        "workflow_route_hint": "human_boundary_approval",
        "blocker_freshness": "fresh",
        "allowed_workflow_routes": ["state_9_blocker_boundary_approval"],
        "blockers": [{
            "id": "external-proof",
            "summary": "external proof required",
            "blocker_signature_id": "sig-external-proof",
            "evidence_fingerprint": "fingerprint-external-proof",
            "source_artifact_generation_id": "generation-external-proof",
            "observed_after_stage_execution_id": "stage-exec-1",
            "observed_after_agent_execution_id": "agent-exec-1",
            "owner_class": "external_environment",
            "class": "remote_host",
            "evidence_freshness": "fresh",
            "allowed_workflow_routes": ["state_9_blocker_boundary_approval"]
        }],
        "hard_blockers": [{
            "id": "external-proof",
            "blocker_signature_id": "sig-external-proof",
            "evidence_fingerprint": "fingerprint-external-proof"
        }]
    })
    .to_string();
    let request = serde_json::json!({
        "schema_version": "blocker_boundary_approval_request_v1",
        "status": "requested",
        "question": "Accept the server-evaluated boundary?",
        "allowed_decisions": ["accept", "reject"],
        "label_to_approval_state": {
            "accept": "granted",
            "reject": "rejected"
        }
    })
    .to_string();
    let stage = domain::ids::StageExecutionId::new().to_string();
    sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES($1,$2,'state_9_quality_gate_boundary_evaluated','Boundary','running',$3)")
        .bind(&stage)
        .bind(run_id.to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .unwrap();
    let outputs = std::collections::BTreeMap::from([
        ("blocker_boundary_status".to_owned(), status),
        ("blocker_boundary_approval_request".to_owned(), request),
    ]);
    let generation = workflow_outputs::commit(
        pool,
        &workflow_outputs::CommitOutputs {
            run_id,
            stage_execution_id: &stage,
            agent_execution_id: None,
            expected_generation: 0,
            idempotency_key: &format!("{fixture_prefix}-boundary-{run_id}"),
            inputs: &[],
            outputs: &outputs,
        },
    )
    .await
    .unwrap();
    // Production indexes both contracts right after the commit.
    for (name, raw_status) in [
        ("blocker_boundary_status", "awaiting_human_boundary_approval"),
        ("blocker_boundary_approval_request", "requested"),
    ] {
        let uri = format!("chainworks://runs/{run_id}/workflow-outputs/{generation}/{name}");
        crate::contract_import::import_body(
            pool,
            ActiveArtifactGenerationInput {
                run_id,
                artifact_id: ArtifactId::new(),
                contract_id: format!("{name}_v1"),
                canonical_path: name.into(),
                raw_path: uri.clone(),
                raw_status: raw_status.into(),
                generation_id: uri,
                source_agent_execution_id: None,
                source_stage_execution_id: Some(stage.clone()),
                source_session_generation_id: None,
                source_work_item_id: None,
                supersedes_generation_id: None,
                output_settlement:
                    domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution,
                partial: false,
                warnings: vec![],
            },
            outputs[name].as_bytes(),
        )
        .await
        .unwrap();
    }
}

pub(crate) async fn seed_run(pool: &sqlx::PgPool, boundary_root_prefix: Option<&str>) -> RunId {
    let idea_id = IdeaId::new();
    let run_id = RunId::new();
    ideas::insert(
        pool,
        &Idea {
            id: idea_id,
            title: "Idea".into(),
            body: "Body".into(),
            workspace_root_path: None,
            project_key: None,
            status: IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await
    .unwrap();
    let mut run = make_run(run_id, idea_id);
    if let Some(prefix) = boundary_root_prefix {
        let boundary_root = std::env::temp_dir().join(format!("{prefix}-{run_id}"));
        run.chainworks_meta_root = Some(boundary_root.to_string_lossy().into_owned());
        run.artifact_root = boundary_root.to_string_lossy().into_owned();
    }
    runs::insert(pool, &run).await.unwrap();
    run_id
}

pub(crate) async fn seed_prepush_generation(pool: &sqlx::PgPool, run_id: RunId) {
    crate::contract_import::import(
        pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: ArtifactId::new(),
            contract_id: "prepush_review_v1".into(),
            canonical_path: "review/prepush.json".into(),
            raw_path: "review/prepush.json".into(),
            raw_status: "PASS_WITH_NOTES".into(),
            generation_id: "gen-1".into(),
            source_agent_execution_id: None,
            source_stage_execution_id: None,
            source_session_generation_id: None,
            source_work_item_id: None,
            supersedes_generation_id: None,
            output_settlement: domain::agent::AgentOutputSettlement::None,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .unwrap();
}

pub(crate) async fn seed_audit_override(pool: &sqlx::PgPool, run_id: RunId, journal_id: &str) {
    artifact_contracts::create_override_and_rebuild(
        pool,
        ArtifactContractOverrideInput {
            run_id,
            contract_id: "audit_report_v1".into(),
            override_type: "implementation_status".into(),
            from_status: "needs_code_fixes".into(),
            to_status: "implemented".into(),
            reason: "operator verified".into(),
            owner: "operator".into(),
            source_artifacts: vec![],
            expires_at_stage: "state_11_manual_release".into(),
            journal_id: journal_id.into(),
        },
    )
    .await
    .unwrap();
}
