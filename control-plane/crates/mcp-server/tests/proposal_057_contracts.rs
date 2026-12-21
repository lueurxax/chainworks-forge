use auth::{Principal, PrincipalClass};
use chrono::Utc;
use db::repos::{artifact_contracts, ideas, rollout_contract_checks, runs};
use domain::artifact_contracts::{ActiveArtifactGenerationInput, ArtifactContractOverrideInput};
use domain::idea::{Idea, IdeaStatus};
use domain::ids::{ArtifactId, IdeaId, RunId};
use domain::run::{Run, RunStatus};
use engine::command_handler::CommandHandler;
use serde_json::{json, Value};

#[path = "../../domain/test-support/records.rs"]
mod test_records;

#[path = "../../../test-support/northbound/contracts.rs"]
mod fixtures;

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    db::writer::register_shared_writer(&pool, std::sync::Arc::new(db::writer::DbWriter::new(pool.clone())))
        .await
        .unwrap();
    pool
}

fn principal(class: PrincipalClass) -> Principal {
    Principal::new("p", class)
}

fn make_handler(pool: &sqlx::PgPool) -> CommandHandler {
    CommandHandler::new(
        pool.clone(),
        engine::event_bus::new_bus(16),
        engine::work_queue::WorkQueue::new(pool.clone()),
    )
}

fn find_report<'a>(payload: &'a Value, kind: &str) -> &'a Value {
    payload["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["report_kind"] == kind)
        .unwrap_or_else(|| panic!("reports.get should include {kind} lane"))
}

fn override_args(run_id: RunId, reason: &str) -> Value {
    json!({
        "run_id": run_id.to_string(),
        "contract_id": "audit_report_v1",
        "override_type": "implementation_status",
        "from_status": "needs_code_fixes",
        "to_status": "implemented",
        "reason": reason,
        "source_artifacts": [],
        "expires_at_stage": "state_11_manual_release",
    })
}

async fn seed_p094_release_rollout_contract(pool: &sqlx::PgPool, run_id: RunId) {
    use rollout_contract_checks::{
        ProjectionIntegrity, RolloutContractDecision, RolloutContractEnforcementMode,
        RolloutContractLifecycleState, RolloutContractStatus, UpsertRolloutContractCheck,
    };

    rollout_contract_checks::upsert_rollout_contract_check(
        pool,
        &UpsertRolloutContractCheck {
            id: uuid::Uuid::new_v4(),
            run_id: run_id.inner(),
            proposal_id: "P094".to_string(),
            proposal_revision_id: "p094-r1".to_string(),
            proposal_content_hash: "sha256:p094-proposal".to_string(),
            contract_object_hash: "sha256:p094-contract".to_string(),
            content_snapshot_id: "artifact-p094".to_string(),
            checker_version: "p094-test-checker".to_string(),
            status: RolloutContractStatus::Pass,
            decision: RolloutContractDecision::Release,
            lifecycle_state: RolloutContractLifecycleState::Terminal,
            enforcement_mode: RolloutContractEnforcementMode::Enforce,
            failure_reasons: vec![],
            diagnostics: vec![],
            waiver: None,
            rollback_disposition: json!({
                "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                "data_loss_risk": "none",
                "steps": ["Return P094 enforcement to dry-run through an audited rollout contract mutation."]
            }),
            projection_integrity: ProjectionIntegrity::Valid,
            cutover_policy_revision: Some("cutover-p094-test".to_string()),
            redaction_state: "partial".to_string(),
            retry_count: 0,
            preflight_timeout_seconds: 45,
        },
        Utc::now(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn proposal_057_reports_get_exposes_canonical_statuses_and_overrides() {
    let pool = test_pool().await;
    let run_id = fixtures::seed_run(&pool, None).await;
    fixtures::seed_prepush_generation(&pool, run_id).await;
    fixtures::seed_audit_override(&pool, run_id, "journal-1").await;

    let payload = mcp_server::tools::reports::execute(
        "reports.get",
        json!({"run_id": run_id.to_string()}),
        &pool,
        &make_handler(&pool),
        &principal(PrincipalClass::Operator),
    )
    .await
    .unwrap();

    let canonical = find_report(&payload, "canonical_artifact_contracts");
    assert_eq!(
        canonical["active_index"]["contracts"]["prepush_review_v1"]["status"],
        "pass"
    );
    assert_eq!(
        canonical["operator_overrides"][0]["to_status"],
        "implemented"
    );
}

#[tokio::test]
async fn proposal_057_runs_get_exposes_canonical_artifact_contract_parity() {
    let pool = test_pool().await;
    let run_id = fixtures::seed_run(&pool, Some("p094-mcp")).await;
    artifact_contracts::upsert_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: ArtifactId::new(),
            contract_id: "prepush_review_v1".into(),
            canonical_path: "review/prepush.json".into(),
            raw_path: "review/prepush.json".into(),
            raw_status: "PASS_WITH_NOTES".into(),
            generation_id: "gen-runs-get".into(),
            output_settlement:
                domain::agent::AgentOutputSettlement::ValidOutputsFromFailedExecution,
            partial: true,
            warnings: vec!["accepted by degraded-output policy".into()],
            ..crate::test_records::artifact_generation()
        },
    )
    .await
    .unwrap();
    fixtures::seed_audit_override(&pool, run_id, "journal-runs-get").await;

    let payload = mcp_server::tools::runs::execute(
        "runs.get",
        json!({"run_id": run_id.to_string()}),
        &pool,
        &make_handler(&pool),
        &principal(PrincipalClass::Operator),
    )
    .await
    .unwrap();

    let contract = &payload["active_artifact_index"]["contracts"]["prepush_review_v1"];
    assert_eq!(contract["status"], "pass");
    assert_eq!(
        contract["output_settlement"],
        "valid_outputs_from_failed_execution"
    );
    assert_eq!(
        payload["run_state_projection"]["active_index_owner"],
        "sqlite"
    );
    assert_eq!(payload["operator_overrides"][0]["to_status"], "implemented");
}

#[tokio::test]
async fn proposal_094_mcp_surfaces_expose_boundary_readback_to_operator() {
    let pool = test_pool().await;
    let run_id = fixtures::seed_run(&pool, Some("p094-mcp")).await;
    fixtures::seed_p094_boundary_status(&pool, run_id, "p094-mcp").await;
    seed_p094_release_rollout_contract(&pool, run_id).await;

    let handler = make_handler(&pool);
    let operator = principal(PrincipalClass::Operator);
    let runs_get = mcp_server::tools::runs::execute(
        "runs.get",
        json!({"run_id": run_id.to_string()}),
        &pool,
        &handler,
        &operator,
    )
    .await
    .unwrap();
    let rb = &runs_get["p094_boundary_readback"];
    assert_eq!(
        rb["blocker_boundary_status"]["status"],
        "awaiting_human_boundary_approval"
    );
    assert_eq!(
        rb["blocker_boundary_status"]["blockers"][0]["blocker_signature_id"],
        "sig-external-proof"
    );
    assert_eq!(
        rb["blocker_boundary_approval_request"]["status"],
        "requested"
    );

    let reports_get = mcp_server::tools::reports::execute(
        "reports.get",
        json!({"run_id": run_id.to_string()}),
        &pool,
        &handler,
        &operator,
    )
    .await
    .unwrap();
    let execution_truth = find_report(&reports_get, "mcp_execution_truth");
    assert_eq!(
        execution_truth["p094_boundary_readback"]["blocker_boundary_status"]
            ["allowed_workflow_routes"],
        json!(["state_9_blocker_boundary_approval"])
    );
    let rd = &execution_truth["p094_rollout_decision"];
    assert_eq!(rd["schemaVersion"], "p094_rollout_decision_readback_v1");
    assert_eq!(rd["ownerDecision"]["state"], "release");
    assert_eq!(rd["ownerDecision"]["source"], "rollout_contract_checks");
    assert_eq!(rd["promotionReadiness"]["enforcingAllowed"], true);
    assert!(rd["ownerDecision"]["rolloutContractEntryId"]
        .as_str()
        .is_some_and(|v| !v.is_empty()));
    assert_eq!(
        rd["metricValues"]["false_external_blocker_rate"]["kind"],
        "gauge"
    );
    assert_eq!(rd["rolloutContractReadback"]["proposal_id"], "P094");

    let canonical = find_report(&reports_get, "canonical_artifact_contracts");
    assert_eq!(
        canonical["p094_boundary_readback"]["blocker_boundary_status"]["workflow_route_hint"],
        "human_boundary_approval"
    );
}

#[tokio::test]
async fn proposal_094_runtime_health_exposes_quality_gate_boundary_mode() {
    let pool = test_pool().await;
    let payload = mcp_server::tools::runtime::execute(json!({}), &pool, None)
        .await
        .unwrap();
    let qgb = &payload["qualityGateBoundary"];
    assert_eq!(payload["schemaVersion"], "runtime_health.v1");
    assert_eq!(qgb["schemaVersion"], "quality_gate_boundary_runtime_v1");
    assert_eq!(qgb["proposalId"], "P094");
    assert_eq!(qgb["mode"], "approval_dry_run");
    assert_eq!(qgb["status"], "available");
    assert!(qgb["allowedModes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "held"));
    assert_eq!(
        qgb["rolloutDecision"]["schemaVersion"],
        "p094_rollout_decision_readback_v1"
    );
    assert_eq!(
        qgb["rolloutDecision"]["auditability"]["enforcementModeChangesRequire"],
        "command_journal_or_rollout_contract_entry"
    );
    assert_eq!(
        qgb["rolloutDecision"]["promotionReadiness"]["enforcingAllowed"],
        false
    );
    assert_eq!(
        qgb["rolloutDecision"]["metricValues"]["accepted_boundary_later_rejected_percent"]["unit"],
        "percent"
    );
}

#[tokio::test]
async fn proposal_057_override_tool_is_operator_only() {
    assert_eq!(
        mcp_server::tools::capability_id_for("artifacts.override_contract"),
        Some(domain::CapabilityToolId::ArtifactsOverrideContract)
    );
    assert_eq!(
        auth::filter_tools(
            &principal(PrincipalClass::Operator),
            &[domain::CapabilityToolId::ArtifactsOverrideContract]
        )
        .len(),
        1
    );
    assert!(auth::filter_tools(
        &principal(PrincipalClass::Observer),
        &[domain::CapabilityToolId::ArtifactsOverrideContract]
    )
    .is_empty());

    let pool = test_pool().await;
    let result = mcp_server::tools::artifacts::execute(
        "artifacts.override_contract",
        override_args(RunId::new(), "operator verified"),
        &pool,
        &make_handler(&pool),
        &principal(PrincipalClass::Observer),
    )
    .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("requires operator principal"),
        "public artifacts.override_contract tool path must fail closed for non-operators"
    );
}

/// R12 API-002 / §9.3 AC-15: `artifacts.override_contract` threads ambient `MCP_REQUEST_ID`.
#[tokio::test]
async fn artifacts_override_contract_attaches_ambient_mcp_request_id_to_journal() {
    use mcp_server::request_context::scope_request_id;

    let pool = test_pool().await;
    let run_id = fixtures::seed_run(&pool, None).await;
    artifact_contracts::upsert_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            run_id,
            artifact_id: ArtifactId::new(),
            contract_id: "audit_report_v1".into(),
            canonical_path: "review/audit.json".into(),
            raw_path: "review/audit.json".into(),
            raw_status: "needs_code_fixes".into(),
            generation_id: "gen-1".into(),
            output_settlement: domain::agent::AgentOutputSettlement::None,
            ..crate::test_records::artifact_generation()
        },
    )
    .await
    .unwrap();

    let handler = make_handler(&pool);
    let payload = scope_request_id(Some("rid-42".into()), async {
        mcp_server::tools::artifacts::execute(
            "artifacts.override_contract",
            override_args(run_id, "operator verified end-to-end"),
            &pool,
            &handler,
            &principal(PrincipalClass::Operator),
        )
        .await
        .unwrap()
    })
    .await;

    let journal_id = payload["journal_id"].as_str().expect("journal_id");
    let recorded = db::repos::command_journal::find_request_id(&pool, journal_id)
        .await
        .unwrap();
    assert_eq!(recorded.as_deref(), Some("rid-42"));
}
#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
