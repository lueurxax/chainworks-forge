use chrono::Utc;
use db::repos::{artifact_contracts, ideas, runs};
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
    pool: &sqlx::SqlitePool,
    run_id: RunId,
    fixture_prefix: &str,
) {
    let dir = std::env::temp_dir().join(format!("{fixture_prefix}-{run_id}"));
    std::fs::create_dir_all(&dir).unwrap();
    let raw_path = dir.join("blocker-boundary-status.json");
    std::fs::write(
        &raw_path,
        serde_json::json!({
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
        .to_string(),
    )
    .unwrap();
    artifact_contracts::upsert_generation_and_rebuild(
        pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: ArtifactId::new(),
            contract_id: "blocker_boundary_status_v1".into(),
            canonical_path: "quality-gate/blocker-boundary-status.json".into(),
            raw_path: raw_path.to_string_lossy().into_owned(),
            raw_status: "unknown".into(),
            generation_id: format!("p094-boundary-{run_id}"),
            source_agent_execution_id: Some("system.quality_gate_boundary".into()),
            source_stage_execution_id: Some("state_9_quality_gate_boundary_evaluated".into()),
            source_session_generation_id: None,
            source_work_item_id: None,
            supersedes_generation_id: None,
            output_settlement:
                domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .unwrap();

    let request_path = dir.join("blocker-boundary-approval-request.json");
    std::fs::write(
        &request_path,
        serde_json::json!({
            "schema_version": "blocker_boundary_approval_request_v1",
            "status": "requested",
            "question": "Accept the server-evaluated boundary?",
            "allowed_decisions": ["accept", "reject"],
            "label_to_approval_state": {
                "accept": "granted",
                "reject": "rejected"
            }
        })
        .to_string(),
    )
    .unwrap();
    artifact_contracts::upsert_generation_and_rebuild(
        pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: ArtifactId::new(),
            contract_id: "blocker_boundary_approval_request_v1".into(),
            canonical_path: "quality-gate/blocker-boundary-approval-request.json".into(),
            raw_path: request_path.to_string_lossy().into_owned(),
            raw_status: "requested".into(),
            generation_id: format!("p094-approval-request-{run_id}"),
            source_agent_execution_id: Some("system.quality_gate_boundary".into()),
            source_stage_execution_id: Some("state_9_quality_gate_boundary_evaluated".into()),
            source_session_generation_id: None,
            source_work_item_id: None,
            supersedes_generation_id: None,
            output_settlement:
                domain::agent::AgentOutputSettlement::ValidOutputsFromCompletedExecution,
            partial: false,
            warnings: vec![],
        },
    )
    .await
    .unwrap();
}

pub(crate) async fn seed_run(pool: &sqlx::SqlitePool, boundary_root_prefix: Option<&str>) -> RunId {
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

pub(crate) async fn seed_prepush_generation(pool: &sqlx::SqlitePool, run_id: RunId) {
    artifact_contracts::upsert_generation_and_rebuild(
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

pub(crate) async fn seed_audit_override(pool: &sqlx::SqlitePool, run_id: RunId, journal_id: &str) {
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
