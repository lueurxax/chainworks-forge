#[path = "fixtures/artifact_generation.rs"]
mod generation;
#[path = "../../domain/test-support/records.rs"]
mod test_records;
#[path = "fixtures/workflow_records.rs"]
mod workflow;

use chrono::Utc;
use db::repos::{artifact_contracts, ideas, runs};
use domain::agent::AgentOutputSettlement;
use domain::artifact_contracts::{ActiveArtifactGenerationInput, ArtifactContractOverrideInput};
use domain::idea::Idea;
use domain::ids::{ArtifactId, IdeaId, RunId};
use domain::run::{Run, RunStatus};
use serde_json::json;

async fn test_pool() -> sqlx::PgPool {
    let pool = crate::pg_fixture::open("").await.unwrap();
    let writer = std::sync::Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

async fn seed_run_with_meta(pool: &sqlx::PgPool, meta_root: Option<String>) -> (RunId, IdeaId) {
    let (idea_id, run_id) = (IdeaId::new(), RunId::new());
    ideas::insert(pool, &Idea { body: "Body".into(), ..workflow::active_idea(idea_id, "Idea", Utc::now()) })
        .await
        .unwrap();
    let run = Run {
        status: RunStatus::WaitingApproval,
        artifact_root: "/tmp/artifacts".into(),
        current_state: Some("state_11_manual_release".into()),
        chainworks_meta_root: meta_root,
        ..workflow::running_run(run_id, idea_id, "wf", "Workflow", Utc::now())
    };
    runs::insert(pool, &run).await.unwrap();
    (run_id, idea_id)
}

async fn seed_run(pool: &sqlx::PgPool) -> (RunId, IdeaId) {
    seed_run_with_meta(pool, None).await
}

async fn setup_with_meta() -> (sqlx::PgPool, tempfile::TempDir, RunId) {
    let (pool, tmp) = (test_pool().await, tempfile::tempdir().unwrap());
    let (run_id, _) = seed_run_with_meta(&pool, Some(tmp.path().to_string_lossy().into_owned())).await;
    (pool, tmp, run_id)
}

fn write_json(root: &std::path::Path, rel: &str, body: serde_json::Value) -> String {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body.to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

async fn contract_field(pool: &sqlx::PgPool, run_id: RunId, contract: &str, field: &str) -> Option<serde_json::Value> {
    artifact_contracts::canonical_contract_field(pool, run_id, contract, field).await.unwrap()
}

async fn active_index(pool: &sqlx::PgPool, run_id: RunId) -> serde_json::Value {
    artifact_contracts::find_run_state_projection(pool, run_id).await.unwrap().expect("projection row").active_index_json
}

async fn upsert(pool: &sqlx::PgPool, input: ActiveArtifactGenerationInput) {
    artifact_contracts::upsert_generation_and_rebuild(pool, input).await.unwrap();
}

async fn upsert_raw(
    pool: &sqlx::PgPool,
    run_id: RunId,
    gen_id: &str,
    contract: &str,
    canonical_path: &str,
    status: &str,
    raw_path: String,
    agent: &str,
    settlement: Option<AgentOutputSettlement>,
) {
    let mut input = ActiveArtifactGenerationInput {
        raw_path,
        source_agent_execution_id: Some(agent.into()),
        ..generation::artifact_generation(run_id, ArtifactId::new(), gen_id, contract, canonical_path, status)
    };
    if let Some(s) = settlement {
        input.output_settlement = s;
    }
    upsert(pool, input).await;
}

async fn upsert_prepush(
    pool: &sqlx::PgPool,
    run_id: RunId,
    gen_id: &str,
    status: &str,
    raw_path: Option<&str>,
    settlement: Option<AgentOutputSettlement>,
    supersedes: Option<&str>,
    warnings: Vec<String>,
) {
    let mut input = ActiveArtifactGenerationInput {
        source_agent_execution_id: Some(gen_id.into()),
        supersedes_generation_id: supersedes.map(Into::into),
        warnings,
        ..generation::prepush_generation(run_id, ArtifactId::new(), gen_id, status)
    };
    if let Some(p) = raw_path {
        input.raw_path = p.into();
    }
    if let Some(s) = settlement {
        input.output_settlement = s;
    }
    upsert(pool, input).await;
}

fn override_input(run_id: RunId, to_status: &str, reason: &str, journal_id: &str) -> ArtifactContractOverrideInput {
    ArtifactContractOverrideInput {
        run_id,
        contract_id: "audit_report_v1".into(),
        override_type: "implementation_status".into(),
        from_status: "needs_code_fixes".into(),
        to_status: to_status.into(),
        reason: reason.into(),
        owner: "operator".into(),
        source_artifacts: vec!["audit/proposal-vs-implementation.json".into()],
        expires_at_stage: "state_11_manual_release".into(),
        journal_id: journal_id.into(),
    }
}

#[test]
fn proposal_094_required_metrics_inventory_and_emitters_are_wired() {
    for metric in [
        "quality_gate_blocker_assessments_total",
        "quality_gate_blocker_validation_rejections_total",
        "quality_gate_blocker_freshness_total",
        "implementation_refine_loops_avoided_total",
        "followup_proposal_seeds_created_total",
        "external_blockers_accepted_total",
        "invalid_blocker_claims_total",
        "review_refresh_required_total",
        "output_settlement_required_before_boundary_total",
        "human_boundary_approval_latency_seconds",
        "post_boundary_reopen_total",
        "false_external_blocker_rate",
        "repeated_blocker_no_progress_total",
        "accepted_boundary_later_rejected_percent",
    ] {
        assert!(db::metrics::P094_REQUIRED_METRICS.contains(&metric), "missing metric: {metric}");
    }
    db::metrics::record_p094_invalid_blocker_claim("missing_evidence");
    db::metrics::record_p094_review_refresh_required("implementation_review");
    db::metrics::record_p094_output_settlement_required_before_boundary("missing_output");
    db::metrics::record_p094_repeated_blocker_no_progress("sig-1");
    db::metrics::record_p094_implementation_refine_loop_avoided("P094");
    db::metrics::record_p094_external_blocker_accepted("remote_environment_required");
    db::metrics::record_p094_boundary_approval("granted");
    db::metrics::record_p094_false_external_blocker_rate("operator_reopened");
    db::metrics::record_p094_accepted_boundary_later_rejected("operator_rejected_boundary");
    db::metrics::record_p094_human_boundary_approval_latency(std::time::Duration::from_secs(3));

    for counter in [
        "invalid_blocker_claims_total",
        "review_refresh_required_total",
        "output_settlement_required_before_boundary_total",
        "repeated_blocker_no_progress_total",
    ] {
        assert_eq!(db::metrics::get_counter(counter), 1, "{counter}");
    }
    assert_eq!(db::metrics::get_counter_with_label("implementation_refine_loops_avoided_total", "proposal_id=P094"), 1);
    assert_eq!(db::metrics::get_gauge("false_external_blocker_rate"), Some(100));
    assert_eq!(db::metrics::get_gauge("accepted_boundary_later_rejected_percent"), Some(100));
    assert_eq!(db::metrics::get_hot_read_p95("human_boundary_approval_latency_seconds"), Some(3));
    let m = db::metrics::p094_rollout_metric_values_json();
    assert_eq!(m["implementation_refine_loops_avoided_total"]["value"], 1);
    assert_eq!(m["false_external_blocker_rate"]["kind"], "gauge");
    assert_eq!(m["accepted_boundary_later_rejected_percent"]["unit"], "percent");
}

#[tokio::test]
async fn proposal_094_followup_seed_generation_records_metric() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let raw_path = write_json(
        tmp.path(),
        "followup-proposal-seed.json",
        json!({"schema_version": "followup_proposal_seed_v1", "status": "seeded", "tail_class": "followup_code_tail"}),
    );
    artifact_contracts::upsert_verified_generation_and_rebuild(
        &pool,
        ActiveArtifactGenerationInput {
            raw_path,
            source_agent_execution_id: Some("lead_orchestrator".into()),
            source_stage_execution_id: Some("state_9_followup_proposal_seeded".into()),
            ..generation::artifact_generation(run_id, ArtifactId::new(), "p094-followup-seed-1", "followup_proposal_seed_v1", "quality-gate/followup-proposal-seed.json", "seeded")
        },
    )
    .await
    .unwrap();
    assert_eq!(db::metrics::get_counter("followup_proposal_seeds_created_total"), 1);
    assert_eq!(db::metrics::get_counter_with_label("followup_proposal_seeds_created_total", "tail_class=followup_code_tail"), 1);
}

#[tokio::test]
async fn proposal_057_active_index_is_postgresql_owned_and_json_export_is_rebuildable() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    upsert_prepush(&pool, run_id, "agent-exec-1", "PASS_WITH_NOTES", None, Some(AgentOutputSettlement::None), None, vec!["normalized PASS_WITH_NOTES to pass".into()]).await;
    assert_eq!(contract_field(&pool, run_id, "prepush_review_report", "status").await, Some(json!("pass")));

    let projection = artifact_contracts::find_run_state_projection(&pool, run_id).await.unwrap().expect("projection row");
    assert_eq!(projection.active_index_json["contracts"]["prepush_review_v1"]["status"], "pass");
    assert_eq!(projection.run_state_json["current_state"], "state_11_manual_release");
    let (active_path, state_path) = (tmp.path().join("artifacts/active-index.json"), tmp.path().join("state/run-state.json"));
    assert!(active_path.exists() && state_path.exists());

    std::fs::write(&active_path, r#"{"schema_version":"stale"}"#).unwrap();
    std::fs::write(&state_path, "not json").unwrap();
    artifact_contracts::rebuild_projection_and_exports(&pool, run_id).await.unwrap();
    let exported_active: serde_json::Value = serde_json::from_slice(&std::fs::read(&active_path).unwrap()).unwrap();
    let exported_state: serde_json::Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    assert_eq!((exported_active["owner"].as_str(), exported_active["contracts"]["prepush_review_v1"]["status"].as_str()), (Some("postgresql"), Some("pass")));
    assert_eq!(exported_state["active_index_owner"], "postgresql");
}

#[tokio::test]
async fn proposal_057_repairs_legacy_invalid_contract_statuses_after_vocab_expansion() {
    let pool = test_pool().await;
    let (run_id, _) = seed_run(&pool).await;
    let now = Utc::now().to_rfc3339();
    pg_test_support::execute!(
        &pool,
        r#"INSERT INTO artifact_contract_generations
           (generation_id, run_id, artifact_id, contract_id, canonical_path, raw_path, raw_status,
            canonical_status, source_agent_execution_id, source_stage_execution_id,
            source_session_generation_id, source_work_item_id, supersedes_generation_id,
            output_settlement, source_generation_verified, valid, partial, warnings_json,
            validation_errors_json, canonical_dimensions_json, created_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)"#,
        "gen-docs-aligned", run_id.to_string(), ArtifactId::new().to_string(), "docs_report_v1",
        "docs/report.json", "docs/report.json", "aligned", "invalid", "agent-docs", "stage-review",
        "session-1", "work-1", Option::<String>::None, "valid_outputs_from_completed_execution",
        1_i64, 0_i64, 0_i64, "[]", r#"["unknown status value: aligned"]"#, "{}", &now,
    );
    assert_eq!(contract_field(&pool, run_id, "docs_report", "status").await, None);
    assert_eq!(artifact_contracts::repair_contract_status_normalization(&pool, run_id).await.unwrap(), 1);
    assert_eq!(contract_field(&pool, run_id, "docs_report", "status").await, Some(json!("pass")));
    let index = active_index(&pool, run_id).await;
    assert_eq!((index["contracts"]["docs_report_v1"]["status"].as_str(), index["contracts"]["docs_report_v1"]["validation_errors"].clone()), (Some("pass"), json!([])));
}

#[tokio::test]
async fn proposal_057_implementation_and_tests_contract_fields_are_canonical() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let raw_path = write_json(
        tmp.path(),
        "implementation/self-assessment.json",
        json!({"implementation_complete": true, "verification_green": true, "remaining_code_tasks": [], "handoff_tasks": [], "known_risks": [], "tests_run": [], "docs_impacted": []}),
    );
    upsert_raw(&pool, run_id, "agent-exec-impl", "implementation_self_assessment_v2", "implementation/self-assessment.json", "complete", raw_path, "agent-exec-impl", Some(AgentOutputSettlement::None)).await;
    upsert(
        &pool,
        ActiveArtifactGenerationInput {
            source_agent_execution_id: Some("agent-exec-tests".into()),
            output_settlement: AgentOutputSettlement::None,
            ..generation::artifact_generation(run_id, ArtifactId::new(), "agent-exec-tests", "tests_result_v1", "implementation/tests.json", "green")
        },
    )
    .await;
    assert_eq!(contract_field(&pool, run_id, "implementation_self_assessment_v2", "implementation_complete").await, Some(json!(true)));
    assert_eq!(contract_field(&pool, run_id, "tests_result_v1", "status").await, Some(json!("green")));
}

#[tokio::test]
async fn proposal_057_operator_override_is_typed_expiring_and_visible() {
    let pool = test_pool().await;
    let (run_id, _) = seed_run(&pool).await;
    artifact_contracts::create_override_and_rebuild(&pool, override_input(run_id, "implemented", "operator verified code complete", "journal-1")).await.unwrap();
    let active = artifact_contracts::list_overrides(&pool, run_id).await.unwrap();
    assert!(active[0].active && active[0].to_status == "implemented");
    assert_eq!(contract_field(&pool, run_id, "audit_report", "implementation_status").await, Some(json!("implemented")));
    let index = active_index(&pool, run_id).await;
    assert_eq!((index["contracts"]["audit_report_v1"]["status"].as_str(), index["contracts"]["audit_report_v1"]["status_overridden"].as_bool()), (Some("implemented"), Some(true)));

    artifact_contracts::expire_overrides_for_stage(&pool, run_id, "state_11_manual_release").await.unwrap();
    assert!(!artifact_contracts::list_overrides(&pool, run_id).await.unwrap()[0].active);
    assert_eq!(contract_field(&pool, run_id, "audit_report", "implementation_status").await, None);
    assert!(artifact_contracts::create_override_and_rebuild(&pool, override_input(run_id, "banana", "invalid override", "journal-invalid")).await.is_err());
}

#[tokio::test]
async fn proposal_057_audit_report_splits_implementation_and_release_evidence_truth() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let audit_path = write_json(
        tmp.path(),
        "audit/proposal-vs-implementation.json",
        json!({"implementation_status": "Implemented", "release_evidence_status": "blocked_pending_operator_evidence"}),
    );
    upsert_raw(&pool, run_id, "audit-agent-exec-1", "audit_report_v1", "audit/proposal-vs-implementation.json", "Implemented", audit_path.clone(), "audit-agent-exec-1", None).await;
    assert_eq!(contract_field(&pool, run_id, "audit_report", "implementation_status").await, Some(json!("implemented")));
    assert_eq!(contract_field(&pool, run_id, "audit_report", "release_evidence_status").await, Some(json!("blocked_pending_operator_evidence")));
    let index = active_index(&pool, run_id).await;
    assert_eq!((index["contracts"]["audit_report_v1"]["implementation_status"].as_str(), index["contracts"]["audit_report_v1"]["release_evidence_status"].as_str()), (Some("implemented"), Some("blocked_pending_operator_evidence")));

    std::fs::write(&audit_path, r#"{"implementation_status":"Implemented","release_evidence_status":"ready"}"#).unwrap();
    artifact_contracts::rebuild_projection_and_exports(&pool, run_id).await.unwrap();
    assert_eq!(contract_field(&pool, run_id, "audit_report", "release_evidence_status").await, Some(json!("blocked_pending_operator_evidence")));
}

#[tokio::test]
async fn proposal_057_active_generation_records_supersession_edge() {
    let pool = test_pool().await;
    let (run_id, _) = seed_run(&pool).await;
    upsert_prepush(&pool, run_id, "agent-exec-a", "PASS", Some("review/prepush-a.json"), None, None, vec![]).await;
    upsert_prepush(&pool, run_id, "agent-exec-b", "PASS_WITH_NOTES", Some("review/prepush-b.json"), None, None, vec![]).await;
    let index = active_index(&pool, run_id).await;
    assert_eq!((index["contracts"]["prepush_review_v1"]["generation_id"].as_str(), index["contracts"]["prepush_review_v1"]["supersedes"].clone()), (Some("agent-exec-b"), json!(["agent-exec-a"])));
}

#[tokio::test]
async fn proposal_057_invalid_contract_is_structured_block_and_disables_raw_fallback() {
    let pool = test_pool().await;
    let (run_id, _) = seed_run(&pool).await;
    upsert_prepush(&pool, run_id, "agent-exec-invalid", "PASSISH", None, Some(AgentOutputSettlement::None), None, vec![]).await;
    let res = artifact_contracts::canonical_contract_field_result(&pool, run_id, "prepush_review_report", "status").await.unwrap();
    assert!(matches!(res, artifact_contracts::CanonicalContractField::MissingControlled { .. }));
    let index = active_index(&pool, run_id).await;
    assert_eq!(index["invalid_required_artifacts"][0]["reason"], "invalid_required_artifact");
    assert_eq!(index["invalid_required_artifacts"][0]["validation_errors"][0], "unknown status value: PASSISH");
}

#[tokio::test]
async fn proposal_057_superseded_invalid_contract_does_not_block_active_valid_contract() {
    let pool = test_pool().await;
    let (run_id, _) = seed_run(&pool).await;
    upsert_prepush(&pool, run_id, "agent-exec-invalid", "PASSISH", Some("review/prepush-invalid.json"), Some(AgentOutputSettlement::None), None, vec![]).await;
    upsert_prepush(&pool, run_id, "agent-exec-valid", "pass", Some("review/prepush-valid.json"), None, Some("agent-exec-invalid"), vec![]).await;
    assert_eq!(contract_field(&pool, run_id, "prepush_review_report", "status").await, Some(json!("pass")));
    let index = active_index(&pool, run_id).await;
    assert_eq!(index["invalid_required_artifacts"], json!([]));
    assert!(!index["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap_or_default().contains("invalid_required_artifact")));
}

#[tokio::test]
async fn proposal_057_agent_written_run_state_is_advisory_and_superseded() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let raw_path = write_json(tmp.path(), "state/run-state.json", json!({"schema_version": "agent-authored", "current_state": "agent_claim"}));
    let mut tx = pool.begin().await.unwrap();
    artifact_contracts::record_run_state_advisory_tx(
        &mut tx,
        ActiveArtifactGenerationInput {
            raw_path: raw_path.clone(),
            source_agent_execution_id: Some("agent-exec-run-state".into()),
            source_work_item_id: Some("work-item-run-state".into()),
            output_settlement: AgentOutputSettlement::None,
            warnings: vec!["agent-authored state/run-state.json is advisory only; PostgreSQL projection remains canonical".into()],
            ..generation::artifact_generation(run_id, ArtifactId::new(), "agent-run-state-1", "run_state_projection_v1", "state/run-state.json", "superseded_advisory")
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    artifact_contracts::export_projection_files(&pool, run_id).await.unwrap();
    let index = active_index(&pool, run_id).await;
    assert_eq!((index["advisory_artifacts"][0]["contract_id"].as_str(), index["advisory_artifacts"][0]["superseded_by"].as_str()), (Some("run_state_projection_v1"), Some("postgresql_run_state_projection")));
    assert!(index["warnings"][0].as_str().unwrap().contains("agent-authored state/run-state.json"));
    let exported: serde_json::Value = serde_json::from_slice(&std::fs::read(&raw_path).unwrap()).unwrap();
    assert_eq!(exported["active_index_owner"], "postgresql");
    assert_ne!(exported["schema_version"], "agent-authored");
}

#[tokio::test]
async fn proposal_094_exposes_decomposition_plan_fields_as_canonical_truth() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let raw_path = write_json(
        tmp.path(),
        "proposal/decomposition-plan.json",
        json!({"schema_version": "proposal_decomposition_plan_v1", "requires_split": false, "implementation_start_decision": "ready_with_declared_boundaries"}),
    );
    upsert_raw(&pool, run_id, "p094-decomposition-1", "proposal_decomposition_plan_v1", "proposal/decomposition-plan.json", "unknown", raw_path, "agent-decomposition", None).await;
    for (field, expected) in [
        ("status", json!("ready_with_declared_boundaries")),
        ("requires_split", json!(false)),
        ("implementation_start_decision", json!("ready_with_declared_boundaries")),
    ] {
        assert_eq!(contract_field(&pool, run_id, "proposal_decomposition_plan", field).await, Some(expected));
    }
    let index = active_index(&pool, run_id).await;
    assert_eq!((index["contracts"]["proposal_decomposition_plan_v1"]["status"].as_str(), index["contracts"]["proposal_decomposition_plan_v1"]["requires_split"].as_bool()), (Some("ready_with_declared_boundaries"), Some(false)));
}

#[tokio::test]
async fn proposal_094_decomposition_split_required_requires_blocking_split_candidate() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let valid_path = write_json(
        tmp.path(),
        "proposal/decomposition-split-required.json",
        json!({
            "schema_version": "proposal_decomposition_plan_v1",
            "requires_split": true,
            "implementation_start_decision": "split_required",
            "split_candidates": [{"candidate_id": "expanded_reliability_matrix", "reason": "The reliability matrix exceeds the current proposal implementation slice.", "recommended_followup_title": "Reliability Matrix Expansion"}]
        }),
    );
    upsert_raw(&pool, run_id, "p094-decomposition-split-valid", "proposal_decomposition_plan_v1", "proposal/decomposition-plan.json", "unknown", valid_path, "agent-decomposition", None).await;
    assert_eq!(contract_field(&pool, run_id, "proposal_decomposition_plan", "status").await, Some(json!("split_required")));
    assert_eq!(contract_field(&pool, run_id, "proposal_decomposition_plan", "requires_split").await, Some(json!(true)));

    let malformed_root = tmp.path().join("malformed-run");
    let (bad_run_id, _) = seed_run_with_meta(&pool, Some(malformed_root.to_string_lossy().into_owned())).await;
    let bad_path = write_json(
        &malformed_root,
        "proposal/decomposition-split-required-empty.json",
        json!({"schema_version": "proposal_decomposition_plan_v1", "requires_split": true, "implementation_start_decision": "ready_with_declared_boundaries", "split_candidates": []}),
    );
    upsert_raw(&pool, bad_run_id, "p094-decomposition-split-invalid", "proposal_decomposition_plan_v1", "proposal/decomposition-plan.json", "unknown", bad_path, "agent-decomposition", None).await;
    assert_eq!(contract_field(&pool, bad_run_id, "proposal_decomposition_plan", "requires_split").await, None);
    assert_eq!(contract_field(&pool, bad_run_id, "proposal_decomposition_plan", "implementation_start_decision").await, None);
}

#[tokio::test]
async fn proposal_094_exposes_blocker_boundary_fields_as_canonical_truth() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let raw_path = write_json(
        tmp.path(),
        "quality/blocker-boundary-status.json",
        json!({
            "schema_version": "blocker_boundary_status_v1",
            "status": "awaiting_human_boundary_approval",
            "followup_proposal_required": true,
            "has_release_blocking_external_blockers": true,
            "has_no_release_blocking_external_blockers": false,
            "projection_integrity": "valid",
            "primary_owner_class": "external",
            "workflow_route_hint": "human_boundary_approval",
            "blocker_freshness": "fresh",
            "allowed_workflow_routes": ["state_9_blocker_boundary_approval"],
            "blockers": [{
                "id": "external-proof", "summary": "external proof required",
                "blocker_signature_id": "sig-external-proof", "evidence_fingerprint": "fingerprint-external-proof",
                "source_artifact_generation_id": "generation-external-proof",
                "observed_after_stage_execution_id": "stage-exec-1", "observed_after_agent_execution_id": "agent-exec-1",
                "owner_class": "external_environment", "class": "remote_host", "evidence_freshness": "fresh",
                "allowed_workflow_routes": ["state_9_blocker_boundary_approval"]
            }],
            "hard_blockers": [{"id": "external-proof", "blocker_signature_id": "sig-external-proof", "evidence_fingerprint": "fingerprint-external-proof"}]
        }),
    );
    upsert_raw(&pool, run_id, "p094-boundary-status-1", "blocker_boundary_status_v1", "quality/blocker-boundary-status.json", "unknown", raw_path, "agent-boundary", None).await;
    for (field, expected) in [
        ("status", json!("awaiting_human_boundary_approval")),
        ("followup_proposal_required", json!(true)),
        ("has_release_blocking_external_blockers", json!(true)),
        ("has_no_release_blocking_external_blockers", json!(false)),
        ("projection_integrity", json!("valid")),
        ("primary_owner_class", json!("external")),
        ("workflow_route_hint", json!("human_boundary_approval")),
        ("blocker_freshness", json!("fresh")),
        ("allowed_workflow_routes", json!(["state_9_blocker_boundary_approval"])),
    ] {
        assert_eq!(contract_field(&pool, run_id, "blocker_boundary_status", field).await, Some(expected), "{field}");
    }
    assert_eq!(contract_field(&pool, run_id, "blocker_boundary_status", "unextracted_future_field").await, None);
    let rb = artifact_contracts::p094_readback_json(&pool, run_id).await.unwrap();
    assert_eq!(rb["schema_version"], "p094_boundary_readback_v1");
    assert_eq!(rb["blocker_boundary_status"]["status"], "awaiting_human_boundary_approval");
    assert_eq!(rb["blocker_boundary_status"]["allowed_workflow_routes"], json!(["state_9_blocker_boundary_approval"]));
    assert_eq!(rb["blocker_boundary_status"]["blockers"][0]["blocker_signature_id"], "sig-external-proof");
    assert_eq!(rb["blocker_boundary_status"]["hard_blockers"][0]["evidence_fingerprint"], "fingerprint-external-proof");
    assert_eq!(rb["followup_proposal_seeds"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn proposal_094_readback_includes_boundary_approval_request_lane() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let raw_path = write_json(
        tmp.path(),
        "quality/blocker-boundary-approval-request.json",
        json!({
            "schema_version": "blocker_boundary_approval_request_v1",
            "status": "requested",
            "question": "Accept the server-evaluated boundary?",
            "allowed_decisions": ["accept", "reject"],
            "label_to_approval_state": {"accept": "granted", "reject": "rejected"}
        }),
    );
    upsert(
        &pool,
        ActiveArtifactGenerationInput {
            raw_path,
            source_agent_execution_id: Some("system.quality_gate_boundary".into()),
            source_stage_execution_id: Some("state_9_quality_gate_boundary_evaluated".into()),
            ..generation::artifact_generation(run_id, ArtifactId::new(), "p094-approval-request-1", "blocker_boundary_approval_request_v1", "quality/blocker-boundary-approval-request.json", "requested")
        },
    )
    .await;
    let rb = artifact_contracts::p094_readback_json(&pool, run_id).await.unwrap();
    assert_eq!((rb["blocker_boundary_approval_request"]["status"].as_str(), rb["blocker_boundary_approval_request"]["label_to_approval_state"]["reject"].as_str()), (Some("requested"), Some("rejected")));
}

#[tokio::test]
async fn proposal_094_readback_rejects_raw_path_outside_run_root_and_symlink() {
    let (pool, _meta, run_id) = setup_with_meta().await;
    let outside = tempfile::tempdir().unwrap();
    let outside_path = write_json(
        outside.path(),
        "blocker-boundary-approval-request.json",
        json!({"schema_version": "blocker_boundary_approval_request_v1", "status": "requested", "secret": "outside-root"}),
    );
    upsert_raw(&pool, run_id, "p094-approval-request-outside-root", "blocker_boundary_approval_request_v1", "quality/blocker-boundary-approval-request.json", "requested", outside_path, "system.quality_gate_boundary", Some(AgentOutputSettlement::None)).await;
    let rb = artifact_contracts::p094_readback_json(&pool, run_id).await.unwrap();
    assert!(rb["blocker_boundary_approval_request"]["secret"].is_null() && rb["blocker_boundary_approval_request"]["status"].is_null());

    #[cfg(unix)]
    {
        let (pool, meta, run_id) = setup_with_meta().await;
        let outside = tempfile::tempdir().unwrap();
        let outside_path = write_json(
            outside.path(),
            "secret.json",
            json!({"schema_version": "blocker_boundary_approval_request_v1", "status": "requested", "secret": "symlink-target"}),
        );
        let link_path = meta.path().join("quality/blocker-boundary-approval-request.json");
        std::fs::create_dir_all(link_path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside_path, &link_path).unwrap();
        upsert_raw(&pool, run_id, "p094-approval-request-symlink", "blocker_boundary_approval_request_v1", "quality/blocker-boundary-approval-request.json", "requested", link_path.to_string_lossy().into_owned(), "system.quality_gate_boundary", Some(AgentOutputSettlement::None)).await;
        let rb = artifact_contracts::p094_readback_json(&pool, run_id).await.unwrap();
        assert!(rb["blocker_boundary_approval_request"]["secret"].is_null() && rb["blocker_boundary_approval_request"]["status"].is_null());
    }
}

#[tokio::test]
async fn proposal_094_normalizes_human_decision_labels_to_durable_approval_state() {
    let (pool, tmp, run_id) = setup_with_meta().await;
    let raw_path = write_json(
        tmp.path(),
        "quality/blocker-boundary-human-decision.json",
        json!({
            "schema_version": "blocker_boundary_human_decision_v1",
            "approval_id": "approval-p094-1",
            "decision_label": "accept",
            "canonical_approval_state": "granted",
            "comment": "Accepted as external evidence tail.",
            "decided_at": "2026-05-26T00:00:00Z",
            "decided_by": "operator"
        }),
    );
    upsert_raw(&pool, run_id, "p094-human-decision-1", "blocker_boundary_human_decision_v1", "quality/blocker-boundary-human-decision.json", "unknown", raw_path, "operator-boundary-approval", Some(AgentOutputSettlement::None)).await;
    assert_eq!(contract_field(&pool, run_id, "blocker_boundary_human_decision", "status").await, Some(json!("granted")));
    let rb = artifact_contracts::p094_readback_json(&pool, run_id).await.unwrap();
    assert_eq!((rb["blocker_boundary_human_decision"]["approval_id"].as_str(), rb["blocker_boundary_human_decision"]["decided_by"].as_str()), (Some("approval-p094-1"), Some("operator")));
}

#[cfg(test)]
mod pg_fixture {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../db/src/test_postgres.rs"));
}
