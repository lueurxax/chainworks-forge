// boundary-no-op: shared test setup for GraphQL and MCP readback.
use chrono::Utc;
use db::repos::{artifact_contracts, artifacts, rollout_contract_checks};
use domain::artifact::{Artifact, ArtifactFormat};
use domain::artifact_contracts::{
    parse_implementation_self_assessment_v2, ContractParseContext,
    IMPLEMENTATION_SELF_ASSESSMENT_ARTIFACT_PATH, IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
};
use domain::ids::{ArtifactId, RunId};
use sqlx::PgPool;

pub(crate) async fn persist_implementation_summary(
    pool: &PgPool,
    run_id: RunId,
    raw: serde_json::Value,
) {
    let artifact = Artifact {
        id: ArtifactId::new(),
        run_id,
        stage_id: "state_8_implementation_continued".into(),
        agent_id: "code_writer".into(),
        name: "implementation_self_assessment".into(),
        contract_id: IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID.into(),
        format: ArtifactFormat::Json,
        file_path: "/tmp/implementation/self-assessment.json".into(),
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
    artifacts::insert(pool, &artifact).await.unwrap();
    let summary = parse_implementation_self_assessment_v2(
        &raw,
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
    let mut tx = pool.begin().await.unwrap();
    artifact_contracts::persist_implementation_self_assessment_summary_tx(
        &mut tx,
        run_id,
        artifact.id,
        &artifact.contract_id,
        &summary,
        artifact.created_at,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

pub(crate) async fn persist_blocked_implementation_summary(
    pool: &PgPool,
    run_id: RunId,
    risk: &str,
    test: &str,
) {
    let raw = serde_json::json!({
        "contract_id": IMPLEMENTATION_SELF_ASSESSMENT_V2_CONTRACT_ID,
        "implementation_complete": true,
        "verification_green": false,
        "remaining_code_tasks": [],
        "handoff_tasks": [],
        "known_risks": [risk],
        "tests_run": [test],
        "docs_impacted": []
    });
    persist_implementation_summary(pool, run_id, raw).await;
}

// Each transport covers a different subset of the rollout scenarios.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(crate) enum RolloutFixture {
    Released,
    Held,
    Report,
}

pub(crate) async fn persist_rollout_contract_readback(
    pool: &PgPool,
    run_id: RunId,
    fixture: RolloutFixture,
) {
    use rollout_contract_checks::{
        ProjectionIntegrity, RolloutContractDecision, RolloutContractEnforcementMode,
        RolloutContractLifecycleState, RolloutContractStatus, UpsertRolloutContractCheck,
    };

    let (status, decision, failure_reasons, diagnostics) = match fixture {
        RolloutFixture::Held => (
            RolloutContractStatus::Fail,
            RolloutContractDecision::Hold,
            vec!["missing_metrics".into()],
            vec!["bounded diagnostic".into()],
        ),
        _ => (
            RolloutContractStatus::Pass,
            RolloutContractDecision::Release,
            vec![],
            vec![],
        ),
    };
    let (snapshot, checker, revision) = match fixture {
        RolloutFixture::Report => ("artifact-1", "test-checker", "cutover-p084-test"),
        _ => ("snapshot-1", "p084-lint-1", "p084-cutover-v1"),
    };
    let now = Utc::now();
    rollout_contract_checks::upsert_rollout_contract_check(
        pool,
        &UpsertRolloutContractCheck {
            id: uuid::Uuid::new_v4(),
            run_id: run_id.inner(),
            proposal_id: "proposal-084".into(),
            proposal_revision_id: "p084-r5".into(),
            proposal_content_hash: "sha256:proposal".into(),
            contract_object_hash: "sha256:contract".into(),
            content_snapshot_id: snapshot.into(),
            checker_version: checker.into(),
            status,
            decision,
            lifecycle_state: RolloutContractLifecycleState::Terminal,
            enforcement_mode: RolloutContractEnforcementMode::Enforce,
            failure_reasons,
            diagnostics,
            waiver: None,
            rollback_disposition: serde_json::json!({
                "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                "data_loss_risk": "none",
                "steps": ["Move enforcement mode through an audited mutation."]
            }),
            projection_integrity: ProjectionIntegrity::Valid,
            cutover_policy_revision: Some(revision.into()),
            redaction_state: "partial".into(),
            retry_count: 0,
            preflight_timeout_seconds: 45,
        },
        now,
    )
    .await
    .unwrap();
}
