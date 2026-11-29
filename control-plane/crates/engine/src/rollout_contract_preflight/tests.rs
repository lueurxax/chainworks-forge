use super::*;
use db::repos::rollout_contract_checks::{
    RolloutContractEnforcementMode, RolloutContractLifecycleState,
};
use domain::{
    artifact::ArtifactFormat,
    ids::{ArtifactId, IdeaId, RunId},
    run::RunStatus,
};
use tempfile::TempDir;

fn stored_check(
    status: RolloutContractStatus,
    decision: RolloutContractDecision,
    enforcement_mode: RolloutContractEnforcementMode,
) -> StoredRolloutContractCheck {
    let now = Utc::now();
    StoredRolloutContractCheck {
        id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
        proposal_id: "proposal-084".to_string(),
        proposal_revision_id: "p084-r5".to_string(),
        proposal_content_hash: "sha256:abc".to_string(),
        contract_object_hash: "sha256:def".to_string(),
        content_snapshot_id: "snapshot".to_string(),
        checker_version: CHECKER_VERSION.to_string(),
        status,
        decision,
        lifecycle_state: RolloutContractLifecycleState::Terminal,
        enforcement_mode,
        failure_reasons: vec![],
        diagnostics: vec![],
        waiver: None,
        rollback_disposition: default_rollback_disposition(),
        projection_integrity: ProjectionIntegrity::Valid,
        cutover_policy_revision: None,
        redaction_state: "none".to_string(),
        retry_count: 0,
        preflight_timeout_seconds: 45,
        created_at: now,
        updated_at: now,
    }
}

fn test_run() -> Run {
    Run {
        id: RunId::new(),
        idea_id: IdeaId::new(),
        status: RunStatus::Running,
        workflow_id: "proposal-implementation".to_string(),
        workflow_title: "Proposal implementation".to_string(),
        workspace_root: "/tmp/workspace".to_string(),
        artifact_root: "/tmp/artifacts".to_string(),
        started_at: Utc::now(),
        current_state: Some("state_7_implementation_started".to_string()),
        ..crate::test_records::run()
    }
}

fn test_artifact(run: &Run, file_path: String) -> Artifact {
    write_valid_rollout_contract_fixtures(std::path::Path::new(&run.workspace_root));
    let file_path = std::path::Path::new(&file_path)
        .strip_prefix(&run.workspace_root)
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or(file_path);
    Artifact {
        id: ArtifactId::new(),
        run_id: run.id,
        stage_id: "approved".to_string(),
        agent_id: "proposal".to_string(),
        name: "approved_proposal".to_string(),
        contract_id: "approved_proposal".to_string(),
        format: ArtifactFormat::Json,
        file_path,
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".to_string(),
        model: None,
        created_at: Utc::now(),
        is_pinned: true,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    }
}

fn write_valid_rollout_contract_fixtures(workspace_root: &std::path::Path) {
    let readback = workspace_root
        .join("docs/evidence/rollout-contract/operator-readback/p084-full-surface.fixture.json");
    let negative =
        workspace_root.join("docs/evidence/rollout-contract/negative/unsafe-path-and-command.json");
    let self_contract_negative = workspace_root.join(
        "docs/evidence/rollout-contract/negative/p084-self-contract-missing-readback-field.json",
    );
    if let Some(parent) = readback.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    if let Some(parent) = negative.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    if let Some(parent) = self_contract_negative.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    if !readback.exists() {
        std::fs::write(&readback, br#"{"schema_version":"operator_readback_v1"}"#).unwrap();
    }
    if !negative.exists() {
        std::fs::write(&negative, br#"{"schema_version":"rollout_contract_v1"}"#).unwrap();
    }
    if !self_contract_negative.exists() {
        std::fs::write(
            &self_contract_negative,
            br#"{"schema_version":"rollout_contract_v1"}"#,
        )
        .unwrap();
    }
}

fn valid_rollout_contract() -> serde_json::Value {
    let required_readback_fields = REQUIRED_OPERATOR_READBACK_FIELDS.to_vec();
    serde_json::json!({
        "schema_version": ROLLOUT_CONTRACT_SCHEMA_VERSION,
        "applicability": "required",
        "gate_aliases": ["proposal-084", "p084"],
        "commands": {
            "allowlist": ["./scripts/test-gate.sh proposal-084"]
        },
        "migrations": {
            "not_applicable": true,
            "justification": "No migration required for this test contract."
        },
        "metrics": {
            "adoption_metric": "new_applicable_proposals_with_passing_rollout_contract_percent",
            "operational_metrics": [
                "rollout_contract_lint_total{proposal_id,status,failure_reason}"
            ]
        },
        "readback_lanes": ["run_report", "mcp", "release_receipt", "graphql"],
        "readback_fields": required_readback_fields,
        "readback_fixture": "docs/evidence/rollout-contract/operator-readback/p084-full-surface.fixture.json",
        "operator_report_fields": REQUIRED_OPERATOR_READBACK_FIELDS.to_vec(),
        "hold_conditions": [],
        "rollback_disposition": {
            "mode": "feature_flag_disable_or_enforcement_mode_permissive",
            "data_loss_risk": "none"
        },
        "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
        "negative_fixtures": {
            "unsafe_path_and_command": "docs/evidence/rollout-contract/negative/unsafe-path-and-command.json"
        }
    })
}

fn audited_policy_record(mode: Option<&str>, expires_at: DateTime<Utc>) -> serde_json::Value {
    let mut record = serde_json::json!({
        "authorized": true,
        "principal_id": "operator:test",
        "audit_event_id": Uuid::new_v4().to_string(),
        "reason_code": "p084_test_policy",
        "expires_at": expires_at.to_rfc3339()
    });
    if let Some(mode) = mode {
        record["mode"] = serde_json::json!(mode);
    }
    record
}

fn test_effective_policy(
    enforcement_mode: RolloutContractEnforcementMode,
) -> EffectivePreflightPolicy {
    EffectivePreflightPolicy {
        enforcement_mode,
        enforcement_mode_reason_code: None,
        enforcement_mode_supplied: true,
        active_waiver: None,
        failures: Vec::new(),
        diagnostics: Vec::new(),
    }
}

fn apply_enforce_policy(run: &mut Run) {
    run.delivery_preflight_json = Some(
        serde_json::json!({
            ROLLOUT_PREFLIGHT_POLICY_KEY: {
                "enforcement_mode": audited_policy_record(
                    Some("enforce"),
                    Utc::now() + chrono::Duration::hours(1)
                )
            }
        })
        .to_string(),
    );
}

async fn insert_test_command_journal(pool: &SqlitePool, id: &str, principal_id: &str) {
    sqlx::query(
        r#"INSERT INTO command_journal
           (id, command_type, payload_json, result_status, run_id, created_at,
            caller_surface, caller_principal_id, caller_principal_class, caller_tool, request_id)
           VALUES (?1, 'StartRun', '{}', 'completed', NULL, ?2,
                   'test', ?3, 'operator', 'test', NULL)"#,
    )
    .bind(id)
    .bind(Utc::now().to_rfc3339())
    .bind(principal_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn test_pool(dir: &TempDir) -> SqlitePool {
    let url = format!("sqlite://{}?mode=rwc", dir.path().join("test.db").display());
    let pool = db::pool::create_pool(&url).await.unwrap();
    let writer = Arc::new(db::writer::DbWriter::new(pool.clone()));
    db::writer::register_shared_writer(&pool, writer)
        .await
        .expect("test shared DbWriter registration failed");
    pool
}

#[test]
fn proposal_current_prompt_example_passes_freeze_readiness() {
    let workspace = TempDir::new().unwrap();
    std::fs::create_dir_all(workspace.path().join("docs/evidence/rollout-contract")).unwrap();
    let proposal = serde_json::json!({
        "schema_version": "proposal_document_v1",
        "proposal_id": "NNN",
        "proposal_revision_id": "pNNN-r1",
        "rollout_contract_v1": proposal_current_freeze_readiness_prompt_example()
    });
    let proposal_path = workspace
        .path()
        .join(".chainworks/proposals/current/proposal.json");

    let failures = proposal_current_freeze_readiness_failures(
        &serde_json::to_vec(&proposal).unwrap(),
        &proposal_path,
        workspace.path().to_string_lossy().as_ref(),
    )
    .unwrap();

    assert!(failures.is_empty(), "unexpected failures: {failures:?}");
}

#[tokio::test]
async fn terminal_failure_mode_uses_run_stamped_enforce_policy() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    apply_enforce_policy(&mut run);

    assert_eq!(
        terminal_failure_enforcement_mode(&pool, &run).await,
        RolloutContractEnforcementMode::Enforce
    );
}

#[tokio::test]
async fn terminal_failure_mode_fails_closed_when_policy_parse_fails() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.delivery_preflight_json = Some("not json".to_string());

    assert_eq!(
        terminal_failure_enforcement_mode(&pool, &run).await,
        RolloutContractEnforcementMode::Enforce
    );
}

#[test]
fn pass_release_allows_under_enforce() {
    let evaluation = evaluate_terminal_check(stored_check(
        RolloutContractStatus::Pass,
        RolloutContractDecision::Release,
        RolloutContractEnforcementMode::Enforce,
    ));
    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert!(!evaluation.would_block);
}

#[test]
fn failing_check_holds_under_enforce() {
    let evaluation = evaluate_terminal_check(stored_check(
        RolloutContractStatus::Fail,
        RolloutContractDecision::Hold,
        RolloutContractEnforcementMode::Enforce,
    ));
    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
}

#[test]
fn failing_check_allows_but_marks_would_block_under_permissive() {
    let evaluation = evaluate_terminal_check(stored_check(
        RolloutContractStatus::Fail,
        RolloutContractDecision::Hold,
        RolloutContractEnforcementMode::Permissive,
    ));
    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert!(evaluation.would_block);
}

#[test]
fn cancelled_check_holds_even_under_permissive() {
    let evaluation = evaluate_terminal_check(stored_check(
        RolloutContractStatus::Cancelled,
        RolloutContractDecision::Hold,
        RolloutContractEnforcementMode::Permissive,
    ));
    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
}

#[tokio::test]
async fn missing_contract_record_allows_in_permissive_with_would_block() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let run = test_run();

    let check = record_preflight_outcome(
        &pool,
        &run,
        None,
        RolloutContractEnforcementMode::Permissive,
        0,
        PreflightOutcome::Missing,
    )
    .await
    .unwrap();
    let evaluation = evaluate_terminal_check(check);

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert!(evaluation.would_block);
    assert_eq!(
        evaluation.check.status,
        RolloutContractStatus::MissingContract
    );
    assert_eq!(evaluation.check.decision, RolloutContractDecision::Hold);
    assert_eq!(
        evaluation.check.failure_reasons,
        vec!["missing_rollout_contract_check"]
    );
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| diagnostic
        == "metric:rollout_contract_permissive_dogfood_total{proposal_id=\"unknown\",status=\"missing_contract\",would_block=\"true\"}=1"));
}

#[tokio::test]
async fn missing_contract_holds_under_stamped_enforce_policy() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);

    let evaluation = implementation_run_start_rollout_contract_preflight(&pool, &run, None)
        .await
        .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
    assert_eq!(
        evaluation.check.status,
        RolloutContractStatus::MissingContract
    );
    assert_eq!(
        evaluation.check.enforcement_mode,
        RolloutContractEnforcementMode::Enforce
    );
    assert_eq!(
        evaluation.check.failure_reasons,
        vec!["missing_rollout_contract_check"]
    );
}

#[tokio::test]
async fn timeout_record_holds_under_enforce() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let run = test_run();

    let check = record_preflight_outcome(
        &pool,
        &run,
        None,
        RolloutContractEnforcementMode::Enforce,
        0,
        PreflightOutcome::Timeout,
    )
    .await
    .unwrap();
    let evaluation = evaluate_terminal_check(check);

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Timeout);
    assert_eq!(evaluation.check.decision, RolloutContractDecision::Hold);
    assert_eq!(
        evaluation.check.failure_reasons,
        vec!["rollout_contract_preflight_timeout"]
    );
    assert_eq!(
        evaluation.check.preflight_timeout_seconds,
        PREFLIGHT_TIMEOUT_SECONDS
    );
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| diagnostic
        == "metric:rollout_contract_run_start_block_total{proposal_id=\"unknown\",reason=\"rollout_contract_preflight_timeout\",enforcement_mode=\"enforce\"}=1"));
}

#[test]
fn preflight_retries_only_infrastructure_errors() {
    assert!(should_retry_preflight_error(&anyhow::anyhow!(
        "upsert rollout_contract_checks: database is locked"
    )));
    assert!(should_retry_preflight_error(&anyhow::anyhow!(
        "write rollout contract check projection /tmp/run/readiness/rollout-contract-check.json"
    )));
    assert!(!should_retry_preflight_error(&anyhow::anyhow!(
        "parse delivery_preflight_json: expected value at line 1 column 1"
    )));
    assert!(!should_retry_preflight_error(&anyhow::anyhow!(
        "invalid_rollout_contract_sidecar: rollout_contract_sidecar must be a string"
    )));
}

#[test]
fn rollout_contract_projection_path_uses_per_run_meta_root_when_available() {
    let mut run = test_run();
    run.chainworks_meta_root = Some(format!(".chainworks/runs/{}", run.id));

    let path = rollout_contract_check_projection_path(&run);

    assert_eq!(
        path,
        std::path::Path::new(&run.workspace_root)
            .join(run.chainworks_meta_root.as_deref().unwrap())
            .join("readiness")
            .join("rollout-contract-check.json")
    );
}

#[test]
fn rollout_contract_projection_path_preserves_legacy_artifact_root_fallback() {
    let run = test_run();

    let path = rollout_contract_check_projection_path(&run);

    assert_eq!(
        path,
        std::path::Path::new(&run.artifact_root)
            .join("readiness")
            .join("rollout-contract-check.json")
    );
}

#[tokio::test]
async fn retry_exhausted_record_holds_under_enforce_and_counts_attempts() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let run = test_run();
    let error = anyhow::anyhow!("upsert rollout_contract_checks: database is locked");

    let check = record_preflight_outcome(
        &pool,
        &run,
        None,
        RolloutContractEnforcementMode::Enforce,
        PREFLIGHT_INFRA_RETRY_BACKOFF_MS.len() as i64,
        PreflightOutcome::RetryExhausted(&error),
    )
    .await
    .unwrap();
    let evaluation = evaluate_terminal_check(check);

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Fail);
    assert_eq!(evaluation.check.decision, RolloutContractDecision::Hold);
    assert_eq!(
        evaluation.check.failure_reasons,
        vec!["rollout_contract_preflight_retry_exhausted"]
    );
    assert_eq!(
        evaluation.check.retry_count,
        PREFLIGHT_INFRA_RETRY_BACKOFF_MS.len() as i64
    );
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| diagnostic
        == "metric:rollout_contract_retry_exhausted_total{proposal_id=\"unknown\",failure_class=\"infrastructure\"}=1"));
}

#[tokio::test]
async fn scheduling_time_waiver_allows_missing_contract_under_enforce() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);
    let mut waiver = audited_policy_record(None, Utc::now() + chrono::Duration::hours(1));
    waiver["state"] = serde_json::json!("active");
    waiver["decision"] = serde_json::json!("waive");
    let waiver_audit_event_id = waiver["audit_event_id"].as_str().unwrap().to_string();
    let waiver_principal_id = waiver["principal_id"].as_str().unwrap().to_string();
    insert_test_command_journal(&pool, &waiver_audit_event_id, &waiver_principal_id).await;
    run.delivery_preflight_json = Some(
        serde_json::json!({
            ROLLOUT_PREFLIGHT_POLICY_KEY: {
                "enforcement_mode": audited_policy_record(Some("enforce"), Utc::now() + chrono::Duration::hours(1)),
                "waiver": waiver
            }
        })
        .to_string(),
    );

    let evaluation = implementation_run_start_rollout_contract_preflight(&pool, &run, None)
        .await
        .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert!(!evaluation.would_block);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Waived);
    assert_eq!(evaluation.check.decision, RolloutContractDecision::Waive);
    assert_eq!(
        evaluation.check.enforcement_mode,
        RolloutContractEnforcementMode::Enforce
    );
    assert!(evaluation.check.waiver.is_some());
    let projection: serde_json::Value = serde_json::from_slice(
        &std::fs::read(rollout_contract_check_projection_path(&run)).unwrap(),
    )
    .unwrap();
    assert_eq!(projection["status"], serde_json::json!("waived"));
    assert_eq!(projection["decision"], serde_json::json!("waive"));
    assert!(projection["waiver"].is_object());
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| diagnostic
        == "metric:rollout_contract_waiver_total{proposal_id=\"unknown\",reason=\"scheduling_time_waiver\",waiver_state=\"active\"}=1"));
}

#[tokio::test]
async fn expired_scheduling_time_waiver_holds_under_enforce() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);
    let mut waiver = audited_policy_record(None, Utc::now() - chrono::Duration::hours(1));
    waiver["state"] = serde_json::json!("active");
    waiver["decision"] = serde_json::json!("waive");
    run.delivery_preflight_json = Some(
        serde_json::json!({
            ROLLOUT_PREFLIGHT_POLICY_KEY: {
                "enforcement_mode": audited_policy_record(Some("enforce"), Utc::now() + chrono::Duration::hours(1)),
                "waiver": waiver
            }
        })
        .to_string(),
    );

    let evaluation = implementation_run_start_rollout_contract_preflight(&pool, &run, None)
        .await
        .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Fail);
    assert_eq!(evaluation.check.decision, RolloutContractDecision::Hold);
    assert!(evaluation
        .check
        .failure_reasons
        .iter()
        .any(|reason| reason.starts_with("expired_waiver:")));
}

#[tokio::test]
async fn cancellation_requested_holds_before_contract_linting() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    run.cancellation_requested_at = Some(Utc::now());

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Cancelled);
    assert_eq!(evaluation.check.decision, RolloutContractDecision::Hold);
    assert_eq!(
        evaluation.check.failure_reasons,
        vec!["rollout_contract_preflight_cancelled"]
    );
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| diagnostic
        == "metric:rollout_contract_preflight_cancelled_total{proposal_id=\"proposal-084\",reason=\"rollout_contract_preflight_cancelled\"}=1"));
    let projection: serde_json::Value = serde_json::from_slice(
        &std::fs::read(rollout_contract_check_projection_path(&run)).unwrap(),
    )
    .unwrap();
    assert_eq!(projection["status"], serde_json::json!("cancelled"));
    assert_eq!(projection["decision"], serde_json::json!("hold"));
}

#[tokio::test]
async fn p084_self_contract_normalizes_to_run_start_rollout_contract() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "metrics": {
            "adoption_metric": {
                "name": "new_applicable_proposals_with_passing_rollout_contract_percent",
                "source": "rollout_contract_check_v1 authoritative records summarized in run reports and release evidence",
                "target": "100% after enforce cutover"
            },
            "operational_metrics": [
                "rollout_contract_lint_total{proposal_id,status,failure_reason}",
                "rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}"
            ]
        },
        "acceptance_criteria": [{
            "id": "ac-006",
            "negative_fixture": "docs/evidence/rollout-contract/negative/p084-self-contract-missing-readback-field.json"
        }],
        "p084_self_contract": {
            "applicability": "required",
            "gate_aliases": ["proposal-084", "p084"],
            "readback_fixture": "docs/evidence/rollout-contract/operator-readback/p084-full-surface.fixture.json",
            "readback_lanes": ["run_report", "release_receipt", "mcp", "graphql"],
            "required_report_fields": REQUIRED_OPERATOR_READBACK_FIELDS,
            "rollback_disposition": {
                "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                "data_loss_risk": "none",
                "steps": ["Move enforcement mode through an audited mutation."]
            }
        }
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .expect("p084_self_contract should normalize to a terminal rollout_contract_v1 check");
    let evaluation = evaluate_terminal_check(check.clone());

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert_eq!(check.status, RolloutContractStatus::Pass);
    assert_eq!(check.decision, RolloutContractDecision::Release);
    assert_eq!(
        check.rollback_disposition["mode"],
        serde_json::json!("feature_flag_disable_or_enforcement_mode_permissive")
    );
    assert_eq!(
        check.rollback_disposition["steps"],
        serde_json::json!(["Move enforcement mode through an audited mutation."])
    );
    assert!(check.diagnostics.iter().any(|diagnostic| {
        diagnostic.contains("rollout_contract_v1 passed")
            && diagnostic.contains("#p084_self_contract")
    }));
    assert!(check.diagnostics.iter().any(|diagnostic| {
        diagnostic
            == "declared_operational_metric:rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}"
    }));
}

#[tokio::test]
async fn inline_contract_creates_pass_record_before_enqueue() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let mut contract = valid_rollout_contract();
    contract["cutover_policy"] = serde_json::json!({
        "revision": "p084-cutover-v1",
        "enforcement_mode_at_cutover": "enforce",
        "applicable_to": "post_ready_implementation_starts",
        "grandfathered_rendering": "not_applicable",
        "effective_timestamp_iso8601": "2026-05-02T00:00:00Z"
    });
    contract["metrics"]["operational_metrics"] = serde_json::json!([
        "rollout_contract_lint_total{proposal_id,status,failure_reason}",
        "rollout_contract_enforcement_mode_total{proposal_id,mode}",
        "rollout_contract_run_start_block_total{proposal_id,reason,enforcement_mode}",
        "rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}"
    ]);
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": contract
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .expect("inline rollout_contract_v1 should produce a terminal check");
    let evaluation = evaluate_terminal_check(check.clone());

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert_eq!(check.status, RolloutContractStatus::Pass);
    assert_eq!(check.decision, RolloutContractDecision::Release);
    assert_eq!(check.proposal_id, "proposal-084");
    assert_eq!(check.proposal_revision_id, "p084-r5");
    assert!(check.failure_reasons.is_empty());
    assert_eq!(check.projection_integrity, ProjectionIntegrity::Valid);
    assert_eq!(
        check.cutover_policy_revision.as_deref(),
        Some("p084-cutover-v1")
    );
    assert!(check.diagnostics.iter().any(|diagnostic| diagnostic.contains(
        "metric:rollout_contract_lint_total{proposal_id=\"proposal-084\",status=\"pass\",failure_reason=\"none\"}=1"
    )));
    assert!(check.diagnostics.iter().any(|diagnostic| diagnostic.contains(
        "metric:rollout_contract_enforcement_mode_total{proposal_id=\"proposal-084\",mode=\"enforce\"}=1"
    )));
    assert!(check
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic == "declared_operational_metric:rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}"));
}

#[tokio::test]
async fn legacy_inline_rollout_contract_alias_creates_pass_record() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/089-temp-artifact-inventory.md",
        "proposal_revision_id": "p089-r2",
        "inline_rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .expect("legacy inline_rollout_contract_v1 should produce a terminal check");

    assert_eq!(check.status, RolloutContractStatus::Pass);
    assert_eq!(check.decision, RolloutContractDecision::Release);
    assert!(check
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.contains("#inline_rollout_contract_v1")));
}

#[tokio::test]
async fn nested_rollout_contract_v1_under_rollout_creates_pass_record() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/089-temp-artifact-inventory.md",
        "proposal_revision_id": "p089-r13",
        "rollout": {
            "rollout_contract_v1": valid_rollout_contract()
        }
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .expect("nested rollout.rollout_contract_v1 should produce a terminal check");

    assert_eq!(check.status, RolloutContractStatus::Pass);
    assert_eq!(check.decision, RolloutContractDecision::Release);
    assert!(check
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.contains("#rollout.rollout_contract_v1")));
}

#[tokio::test]
async fn duplicate_rollout_contract_aliases_fail_closed_when_values_differ() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();

    let mut legacy_contract = valid_rollout_contract();
    legacy_contract["gate_aliases"] = serde_json::json!(["proposal-legacy"]);
    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/089-temp-artifact-inventory.md",
        "proposal_revision_id": "p089-r2",
        "rollout_contract_v1": valid_rollout_contract(),
        "inline_rollout_contract_v1": legacy_contract
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .expect("duplicate rollout contract sources should produce a terminal check");

    assert_eq!(check.status, RolloutContractStatus::Fail);
    assert_eq!(check.decision, RolloutContractDecision::Hold);
    assert!(check
        .failure_reasons
        .iter()
        .any(|reason| reason.starts_with("duplicate_source:")));
}

#[tokio::test]
async fn cutover_policy_grandfathers_pre_cutover_runs_as_not_applicable() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    run.started_at = chrono::DateTime::parse_from_rfc3339("2026-05-01T23:59:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let proposal_path = dir.path().join("approved-proposal.json");
    let mut contract = valid_rollout_contract();
    contract["cutover_policy"] = serde_json::json!({
        "revision": "p084-cutover-v1",
        "enforcement_mode_at_cutover": "enforce",
        "applicable_to": "post_ready_implementation_starts",
        "grandfathered_rendering": "not_applicable",
        "effective_timestamp_iso8601": "2026-05-02T00:00:00Z"
    });
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": contract
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert!(!evaluation.would_block);
    assert_eq!(
        evaluation.check.status,
        RolloutContractStatus::NotApplicable
    );
    assert_eq!(
        evaluation.check.decision,
        RolloutContractDecision::NotApplicable
    );
    assert_eq!(
        evaluation.check.enforcement_mode,
        RolloutContractEnforcementMode::Enforce
    );
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| {
        diagnostic == "rollout_contract_cutover_grandfathered_until=2026-05-02T00:00:00+00:00"
    }));
}

#[tokio::test]
async fn invalid_inline_contract_creates_hold_record_under_enforce() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();

    let mut contract = valid_rollout_contract();
    contract["commands"]["allowlist"] =
        serde_json::json!(["./scripts/test-gate.sh proposal-084 && rm"]);
    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": contract
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .expect("invalid inline rollout_contract_v1 should produce a terminal check");
    let evaluation = evaluate_terminal_check(check.clone());

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
    assert_eq!(check.status, RolloutContractStatus::Fail);
    assert_eq!(check.decision, RolloutContractDecision::Hold);
    assert!(check
        .failure_reasons
        .iter()
        .any(|reason| reason.starts_with("unsafe_command:")));
    assert!(check.diagnostics.iter().any(|diagnostic| diagnostic
        .contains("metric:rollout_contract_run_start_block_total{proposal_id=\"proposal-084\"")));
}

#[test]
fn lint_rejects_control_characters_in_any_contract_string() {
    let dir = TempDir::new().unwrap();
    write_valid_rollout_contract_fixtures(dir.path());
    let mut contract = valid_rollout_contract();
    contract["commands"]["allowlist"] =
        serde_json::json!(["./scripts/test-gate.sh proposal-084\u{0007}"]);
    contract["metrics"]["adoption_metric"] =
        serde_json::json!("new_applicable_proposals\u{0008}_percent");

    let workspace_root = dir.path().to_string_lossy();
    let lint = lint_rollout_contract(&contract, &workspace_root);

    assert!(lint.failures.iter().any(|failure| failure
        .contains("control_characters: control character U+0007 in commands.allowlist[0]")));
    assert!(lint.failures.iter().any(|failure| failure
        .contains("control_characters: control character U+0008 in rollout_contract_v1.metrics.adoption_metric")));
}

#[test]
fn lint_rejects_public_extraction_failure_field() {
    let dir = TempDir::new().unwrap();
    write_valid_rollout_contract_fixtures(dir.path());
    let mut contract = valid_rollout_contract();
    contract["p084_extraction_failures"] = serde_json::json!(["operator supplied"]);

    let workspace_root = dir.path().to_string_lossy();
    let lint = lint_rollout_contract(&contract, &workspace_root);

    assert!(lint.failures.iter().any(|failure| failure
        == "unknown_field: rollout_contract_v1.p084_extraction_failures is not allowed"));
}

#[test]
fn lint_accepts_hold_conditions_detail_string_map() {
    let dir = TempDir::new().unwrap();
    write_valid_rollout_contract_fixtures(dir.path());
    let mut contract = valid_rollout_contract();
    contract["hold_conditions_detail"] = serde_json::json!({
        "missing_gate_alias": "Both aliases must run the same proof slice.",
        "missing_schema_proof": "Every referenced schema symbol needs proof."
    });

    let workspace_root = dir.path().to_string_lossy();
    let lint = lint_rollout_contract(&contract, &workspace_root);

    assert!(
        lint.failures.is_empty(),
        "hold_conditions_detail map should be valid: {:?}",
        lint.failures
    );
}

#[test]
fn lint_rejects_missing_readback_fixture_path() {
    let dir = TempDir::new().unwrap();
    write_valid_rollout_contract_fixtures(dir.path());
    let mut contract = valid_rollout_contract();
    contract["readback_fixture"] =
        serde_json::json!("docs/evidence/rollout-contract/operator-readback/missing.json");

    let workspace_root = dir.path().to_string_lossy();
    let lint = lint_rollout_contract(&contract, &workspace_root);

    assert!(lint
        .failures
        .iter()
        .any(|failure| failure.starts_with("missing_fixture_path: readback_fixture")));
}

#[test]
fn lint_rejects_missing_negative_fixture_path() {
    let dir = TempDir::new().unwrap();
    write_valid_rollout_contract_fixtures(dir.path());
    let mut contract = valid_rollout_contract();
    contract["negative_fixtures"]["missing"] =
        serde_json::json!("docs/evidence/rollout-contract/negative/missing.json");

    let workspace_root = dir.path().to_string_lossy();
    let lint = lint_rollout_contract(&contract, &workspace_root);

    assert!(lint
        .failures
        .iter()
        .any(|failure| failure.starts_with("missing_fixture_path: negative_fixtures.missing")));
}

#[test]
fn materialize_missing_rollout_fixture_placeholders_unblocks_declared_paths() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("docs/evidence/rollout-contract")).unwrap();
    let mut contract = valid_rollout_contract();
    contract["readback_fixture"] = serde_json::json!(
        "docs/evidence/rollout-contract/operator-readback/p085-test-full-surface.fixture.json"
    );
    contract["negative_fixtures"] = serde_json::json!({
        "missing_affordance_row": "docs/evidence/rollout-contract/negative/p085-test-missing-affordance-row.json"
    });
    let proposal = serde_json::json!({
        "title": "P085 fixture materialization test",
        "proposal_revision_id": "p085-test-r1",
        "rollout_contract_v1": contract
    });
    let data = serde_json::to_vec(&proposal).unwrap();
    let proposal_path = dir.path().join("proposal.json");
    let workspace_root = dir.path().to_string_lossy();

    let before =
        approved_proposal_rollout_contract_lint_failures(&data, &proposal_path, &workspace_root)
            .unwrap();
    assert!(before
        .iter()
        .any(|failure| failure.starts_with("missing_fixture_path: readback_fixture")));
    assert!(before.iter().any(|failure| {
        failure.starts_with("missing_fixture_path: negative_fixtures.missing_affordance_row")
    }));

    let materialized = materialize_missing_rollout_contract_fixture_placeholders(
        &data,
        &proposal_path,
        &workspace_root,
    )
    .unwrap();

    assert_eq!(materialized.len(), 2);
    assert!(dir
        .path()
        .join(
            "docs/evidence/rollout-contract/operator-readback/p085-test-full-surface.fixture.json"
        )
        .exists());
    assert!(dir
        .path()
        .join("docs/evidence/rollout-contract/negative/p085-test-missing-affordance-row.json")
        .exists());
    let after =
        approved_proposal_rollout_contract_lint_failures(&data, &proposal_path, &workspace_root)
            .unwrap();
    assert!(
        after.is_empty(),
        "materialized placeholders should satisfy path presence without weakening schema lint: {after:?}"
    );
}

#[tokio::test]
async fn policy_record_requires_operator_start_run_journal_entry() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let principal_id = "operator:test";
    let audit_event_id = Uuid::new_v4().to_string();
    sqlx::query(
        r#"INSERT INTO command_journal
           (id, command_type, payload_json, result_status, run_id, created_at,
            caller_surface, caller_principal_id, caller_principal_class, caller_tool, request_id)
           VALUES (?1, 'RetryStage', '{}', 'completed', NULL, ?2,
                   'test', ?3, 'agent', 'test', NULL)"#,
    )
    .bind(&audit_event_id)
    .bind(Utc::now().to_rfc3339())
    .bind(principal_id)
    .execute(&pool)
    .await
    .unwrap();
    let mut record =
        audited_policy_record(Some("permissive"), Utc::now() + chrono::Duration::hours(1));
    record["principal_id"] = serde_json::json!(principal_id);
    record["audit_event_id"] = serde_json::json!(audit_event_id);

    let validation = validated_policy_record(&pool, &record, "enforcement_mode", Utc::now())
        .await
        .unwrap();

    match validation {
        PolicyRecordValidation::Invalid(failures) => {
            assert!(failures
                .iter()
                .any(|failure| { failure.contains("must be a StartRun command") }));
            assert!(failures
                .iter()
                .any(|failure| { failure.contains("principal class must be operator") }));
        }
        PolicyRecordValidation::Valid(_) => panic!("non-operator non-StartRun policy passed"),
    }
}

#[tokio::test]
async fn oversized_approved_proposal_creates_bounded_hold_record_under_enforce() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);

    let proposal_path = dir.path().join("approved-proposal.json");
    std::fs::write(
        &proposal_path,
        vec![b' '; (MAX_ROLLOUT_CONTRACT_INPUT_BYTES + 1) as usize],
    )
    .unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Fail);
    assert_eq!(
        evaluation.check.failure_reasons,
        vec!["invalid_approved_proposal_artifact"]
    );
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| {
        diagnostic.contains("read approved proposal artifact")
            && diagnostic.contains("exceeds")
            && diagnostic.len() < 1024
    }));
}

#[tokio::test]
async fn preflight_writes_rollout_contract_check_projection() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    let projection_path = rollout_contract_check_projection_path(&run);
    let projection: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&projection_path).unwrap()).unwrap();
    assert_eq!(
        projection["schema_version"],
        serde_json::json!("rollout_contract_check_v1")
    );
    assert_eq!(
        projection["authoritative_record_id"],
        serde_json::json!(evaluation.check.id.to_string())
    );
    assert_eq!(projection["status"], serde_json::json!("pass"));
    assert_eq!(projection["decision"], serde_json::json!("release"));
    assert_eq!(
        projection["projection_integrity"],
        serde_json::json!("valid")
    );
    assert_eq!(
        projection["timeouts"]["preflight_timeout_seconds"],
        serde_json::json!(PREFLIGHT_TIMEOUT_SECONDS)
    );
    assert!(projection.get("preflight_timeout_seconds").is_none());
}

#[tokio::test]
async fn preflight_does_not_fail_when_projection_write_is_denied() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.chainworks_meta_root = Some("not-a-directory/run-meta".to_string());
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);
    std::fs::write(dir.path().join("not-a-directory"), b"file").unwrap();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert!(!evaluation.would_block);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Pass);
}

#[tokio::test]
async fn concurrent_preflight_reuses_same_terminal_record() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let (first, second) = tokio::join!(
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact)),
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact)),
    );
    let first = first.unwrap();
    let second = second.unwrap();

    assert_eq!(first.action, RolloutContractPreflightAction::Allow);
    assert_eq!(second.action, RolloutContractPreflightAction::Allow);
    assert_eq!(first.check.id, second.check.id);
    let terminal_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rollout_contract_checks WHERE run_id = ?1 AND lifecycle_state = 'terminal'",
    )
    .bind(run.id.inner().to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(terminal_count, 1);
}

#[tokio::test]
async fn missing_existing_projection_self_heals_from_authoritative_record() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());
    let stored = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .unwrap();

    let projection_path = rollout_contract_check_projection_path(&run);
    assert!(!projection_path.exists());

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert_eq!(evaluation.check.id, stored.id);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Pass);
    assert_eq!(
        evaluation.check.projection_integrity,
        ProjectionIntegrity::Valid
    );
    let projection: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&projection_path).unwrap()).unwrap();
    assert_eq!(
        projection["authoritative_record_id"],
        serde_json::json!(stored.id.to_string())
    );
    assert_eq!(projection["status"], serde_json::json!("pass"));
    assert_eq!(
        projection["projection_integrity"],
        serde_json::json!("valid")
    );
}

#[tokio::test]
async fn terminal_check_is_not_reused_after_approved_proposal_hash_drift() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let first = implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
        .await
        .unwrap();
    assert_eq!(first.action, RolloutContractPreflightAction::Allow);

    let mut changed_contract = valid_rollout_contract();
    changed_contract["commands"]["allowlist"] =
        serde_json::json!(["./scripts/test-gate.sh proposal-084 && rm"]);
    let changed_proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r6",
        "rollout_contract_v1": changed_contract
    });
    std::fs::write(
        &proposal_path,
        serde_json::to_vec(&changed_proposal).unwrap(),
    )
    .unwrap();

    let second = implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
        .await
        .unwrap();

    assert_ne!(first.check.id, second.check.id);
    assert_eq!(second.action, RolloutContractPreflightAction::Hold);
    assert!(second.would_block);
    assert_eq!(second.check.status, RolloutContractStatus::Stale);
    assert_eq!(
        second.check.failure_reasons,
        vec!["stale_rollout_contract_check_hash_drift"]
    );
    assert!(second
        .check
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.contains("proposal_content_hash")));
}

#[tokio::test]
async fn missing_contract_check_recomputes_after_approved_proposal_repair() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);

    let missing = implementation_run_start_rollout_contract_preflight(&pool, &run, None)
        .await
        .unwrap();
    assert_eq!(missing.action, RolloutContractPreflightAction::Hold);
    assert_eq!(missing.check.status, RolloutContractStatus::MissingContract);

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let repaired =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_ne!(missing.check.id, repaired.check.id);
    assert_eq!(repaired.action, RolloutContractPreflightAction::Allow);
    assert_eq!(repaired.check.status, RolloutContractStatus::Pass);
    assert_eq!(repaired.check.decision, RolloutContractDecision::Release);
    assert_eq!(
        repaired.check.projection_integrity,
        ProjectionIntegrity::Valid
    );
}

#[tokio::test]
async fn stale_check_without_prior_green_recomputes_after_operator_repair() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);

    let missing = implementation_run_start_rollout_contract_preflight(&pool, &run, None)
        .await
        .unwrap();
    assert_eq!(missing.check.status, RolloutContractStatus::MissingContract);

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());
    let current_identity = current_contract_identity(&run, Some(&artifact))
        .unwrap()
        .unwrap();
    let drift = current_identity.drift_from(&missing.check).unwrap();
    let stale = upsert_hash_drift_contract_check(&pool, &missing.check, &drift, 0)
        .await
        .unwrap();
    assert_eq!(stale.status, RolloutContractStatus::Stale);

    let repaired =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_ne!(stale.id, repaired.check.id);
    assert_eq!(repaired.action, RolloutContractPreflightAction::Allow);
    assert_eq!(repaired.check.status, RolloutContractStatus::Pass);
    assert_eq!(repaired.check.decision, RolloutContractDecision::Release);
    assert_eq!(
        repaired.check.projection_integrity,
        ProjectionIntegrity::Valid
    );
}

#[tokio::test]
async fn stale_hash_drift_with_prior_green_recomputes_on_next_preflight() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let first = implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
        .await
        .unwrap();
    assert_eq!(first.action, RolloutContractPreflightAction::Allow);
    assert_eq!(first.check.status, RolloutContractStatus::Pass);

    let revised = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r6",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&revised).unwrap()).unwrap();

    let stale = implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
        .await
        .unwrap();
    assert_eq!(stale.action, RolloutContractPreflightAction::Hold);
    assert_eq!(stale.check.status, RolloutContractStatus::Stale);
    assert_eq!(
        stale.check.failure_reasons,
        vec!["stale_rollout_contract_check_hash_drift"]
    );

    let reindexed =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();
    assert_ne!(stale.check.id, reindexed.check.id);
    assert_eq!(reindexed.action, RolloutContractPreflightAction::Allow);
    assert_eq!(reindexed.check.status, RolloutContractStatus::Pass);
    assert_eq!(reindexed.check.decision, RolloutContractDecision::Release);
    assert_eq!(reindexed.check.proposal_revision_id, "p084-r6");
    assert_eq!(
        reindexed.check.projection_integrity,
        ProjectionIntegrity::Valid
    );
}

#[tokio::test]
async fn proposal_content_hash_is_derived_from_current_artifact_bytes() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    let data = serde_json::to_vec(&proposal).unwrap();
    std::fs::write(&proposal_path, &data).unwrap();
    let mut artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());
    artifact.checksum_sha256 = Some("deadbeef".to_string());

    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .unwrap();
    let digest = sha2::Sha256::digest(&data);

    assert_eq!(check.proposal_content_hash, format!("sha256:{digest:x}"));
}

#[tokio::test]
async fn absolute_approved_proposal_artifact_path_holds_and_scrubs_diagnostic() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    std::fs::write(&proposal_path, b"{}").unwrap();
    let mut artifact = test_artifact(&run, "approved-proposal.json".to_string());
    artifact.file_path = proposal_path.to_string_lossy().to_string();

    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(check.status, RolloutContractStatus::Fail);
    assert_eq!(
        check.failure_reasons,
        vec!["unsafe_approved_proposal_artifact_path"]
    );
    assert_eq!(check.redaction_state, "partial");
    assert!(check
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.contains("<workspace>")));
}

#[test]
fn default_enforcement_mode_fails_closed_without_operator_policy() {
    assert_eq!(
        default_rollout_contract_enforcement_mode(),
        RolloutContractEnforcementMode::Enforce
    );
}

#[test]
fn bounded_rollout_contract_input_rejects_oversized_files() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("oversized.json");
    std::fs::write(
        &path,
        vec![b' '; (MAX_ROLLOUT_CONTRACT_INPUT_BYTES + 1) as usize],
    )
    .unwrap();

    let error = read_bounded_rollout_contract_input(&path).unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("exceeds"));
}

#[cfg(unix)]
#[tokio::test]
async fn sidecar_symlink_escape_creates_hold_record() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();
    apply_enforce_policy(&mut run);

    let fixture_dir = dir.path().join("docs/evidence/rollout-contract");
    std::fs::create_dir_all(&fixture_dir).unwrap();
    let outside = dir.path().join("outside-sidecar.json");
    std::fs::write(
        &outside,
        serde_json::to_vec(&valid_rollout_contract()).unwrap(),
    )
    .unwrap();
    let sidecar = fixture_dir.join("sidecar.json");
    std::os::unix::fs::symlink(&outside, &sidecar).unwrap();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_sidecar": "docs/evidence/rollout-contract/sidecar.json"
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Fail);
    assert!(evaluation
        .check
        .failure_reasons
        .iter()
        .any(|reason| reason.contains("unsafe_path")));
}

#[tokio::test]
async fn tampered_existing_projection_holds_under_enforce() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());
    let check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .unwrap();
    write_rollout_contract_check_projection(&run, &check).unwrap();

    let projection_path = rollout_contract_check_projection_path(&run);
    let mut projection: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&projection_path).unwrap()).unwrap();
    projection["status"] = serde_json::json!("pass_but_modified");
    std::fs::write(&projection_path, serde_json::to_vec(&projection).unwrap()).unwrap();

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Hold);
    assert!(evaluation.would_block);
    assert_eq!(
        evaluation.check.status,
        RolloutContractStatus::TamperDetected
    );
    assert_eq!(
        evaluation.check.projection_integrity,
        ProjectionIntegrity::TamperDetected
    );
    assert_eq!(
        evaluation.check.failure_reasons,
        vec!["tamper_detected_rollout_contract_projection"]
    );
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| diagnostic
        == "metric:rollout_contract_tamper_or_stale_projection_total{proposal_id=\"proposal-084\",projection_integrity=\"tamper_suspect\"}=1"));
    let rewritten: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&projection_path).unwrap()).unwrap();
    assert_eq!(rewritten["status"], serde_json::json!("tamper_detected"));
    assert_eq!(
        rewritten["projection_integrity"],
        serde_json::json!("tamper_detected")
    );
}

#[tokio::test]
async fn stale_existing_projection_allows_but_marks_would_block_under_permissive() {
    let dir = TempDir::new().unwrap();
    let pool = test_pool(&dir).await;
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().to_string();
    run.artifact_root = dir
        .path()
        .join("run-artifacts")
        .to_string_lossy()
        .to_string();

    let proposal_path = dir.path().join("approved-proposal.json");
    let proposal = serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": valid_rollout_contract()
    });
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().to_string());
    let first_check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Permissive),
        0,
    )
    .await
    .unwrap()
    .unwrap();
    write_rollout_contract_check_projection(&run, &first_check).unwrap();

    let replacement = UpsertRolloutContractCheck {
        id: Uuid::new_v4(),
        run_id: first_check.run_id,
        proposal_id: first_check.proposal_id.clone(),
        proposal_revision_id: first_check.proposal_revision_id.clone(),
        proposal_content_hash: first_check.proposal_content_hash.clone(),
        contract_object_hash: first_check.contract_object_hash.clone(),
        content_snapshot_id: first_check.content_snapshot_id.clone(),
        checker_version: first_check.checker_version.clone(),
        status: RolloutContractStatus::Pass,
        decision: RolloutContractDecision::Release,
        lifecycle_state: RolloutContractLifecycleState::Terminal,
        enforcement_mode: RolloutContractEnforcementMode::Permissive,
        failure_reasons: vec![],
        diagnostics: vec!["replacement authoritative record".to_string()],
        waiver: None,
        rollback_disposition: first_check.rollback_disposition.clone(),
        projection_integrity: ProjectionIntegrity::Valid,
        cutover_policy_revision: None,
        redaction_state: "none".to_string(),
        retry_count: 0,
        preflight_timeout_seconds: 45,
    };
    rollout_contract_checks::upsert_rollout_contract_check(
        &pool,
        &replacement,
        first_check.updated_at + chrono::Duration::seconds(1),
    )
    .await
    .unwrap();

    let evaluation =
        implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
            .await
            .unwrap();

    assert_eq!(evaluation.action, RolloutContractPreflightAction::Allow);
    assert!(evaluation.would_block);
    assert_eq!(evaluation.check.status, RolloutContractStatus::Stale);
    assert_eq!(
        evaluation.check.projection_integrity,
        ProjectionIntegrity::Stale
    );
    assert_eq!(
        evaluation.check.failure_reasons,
        vec!["stale_rollout_contract_projection"]
    );
    assert!(evaluation.check.diagnostics.iter().any(|diagnostic| diagnostic
        == "metric:rollout_contract_tamper_or_stale_projection_total{proposal_id=\"proposal-084\",projection_integrity=\"stale\"}=1"));
}
