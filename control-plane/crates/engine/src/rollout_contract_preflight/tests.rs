use std::path::Path;
use super::*;
use db::repos::rollout_contract_checks::{RolloutContractEnforcementMode, RolloutContractLifecycleState};
use domain::{
    artifact::ArtifactFormat,
    ids::{ArtifactId, IdeaId, RunId},
    run::RunStatus,
};
use tempfile::TempDir;

struct TestCtx {
    dir: TempDir,
    pool: PgPool,
    run: Run,
}

impl TestCtx {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let url = format!("{}", dir.path().join("test.db").display());
        let pool = crate::pg_fixture::open(&url).await.unwrap();
        let writer = Arc::new(db::writer::DbWriter::new(pool.clone()));
        db::writer::register_shared_writer(&pool, writer)
            .await
            .expect("test shared DbWriter registration failed");
        let mut run = test_run();
        run.workspace_root = dir.path().to_string_lossy().to_string();
        run.artifact_root = dir.path().join("run-artifacts").to_string_lossy().to_string();
        Self { dir, pool, run }
    }

    async fn enforced() -> Self {
        let mut ctx = Self::new().await;
        apply_enforce_policy(&mut ctx.run);
        ctx
    }

    fn write_proposal(&self, proposal: &serde_json::Value) -> Artifact {
        let path = self.dir.path().join("approved-proposal.json");
        std::fs::write(&path, serde_json::to_vec(proposal).unwrap()).unwrap();
        test_artifact(&self.run, path.to_string_lossy().to_string())
    }

    fn write_p084_contract(&self, contract: serde_json::Value) -> Artifact {
        self.write_proposal(&p084_proposal(contract))
    }

    async fn preflight(&self, artifact: Option<&Artifact>) -> RolloutContractPreflightEvaluation {
        implementation_run_start_rollout_contract_preflight(&self.pool, &self.run, artifact)
            .await
            .unwrap()
    }

    async fn lint_upsert(&self, artifact: &Artifact, mode: RolloutContractEnforcementMode) -> StoredRolloutContractCheck {
        upsert_linted_contract_check(&self.pool, &self.run, artifact, &test_effective_policy(mode), 0)
            .await
            .unwrap()
            .unwrap()
    }

    fn read_projection(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(rollout_contract_check_projection_path(&self.run)).unwrap()).unwrap()
    }
}

fn p084_proposal(contract: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_v1": contract
    })
}

fn stored_check(
    status: RolloutContractStatus,
    decision: RolloutContractDecision,
    enforcement_mode: RolloutContractEnforcementMode,
) -> StoredRolloutContractCheck {
    let now = Utc::now();
    StoredRolloutContractCheck {
        id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
        proposal_id: "proposal-084".into(),
        proposal_revision_id: "p084-r5".into(),
        proposal_content_hash: "sha256:abc".into(),
        contract_object_hash: "sha256:def".into(),
        content_snapshot_id: "snapshot".into(),
        checker_version: CHECKER_VERSION.into(),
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
        redaction_state: "none".into(),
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
        workflow_id: "proposal-implementation".into(),
        workflow_title: "Proposal implementation".into(),
        workspace_root: "/tmp/workspace".into(),
        artifact_root: "/tmp/artifacts".into(),
        started_at: Utc::now(),
        current_state: Some("state_7_implementation_started".into()),
        ..crate::test_records::run()
    }
}

fn test_artifact(run: &Run, file_path: String) -> Artifact {
    write_valid_rollout_contract_fixtures(Path::new(&run.workspace_root));
    let file_path = Path::new(&file_path)
        .strip_prefix(&run.workspace_root)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or(file_path);
    Artifact {
        id: ArtifactId::new(),
        run_id: run.id,
        stage_id: "approved".into(),
        agent_id: "proposal".into(),
        name: "approved_proposal".into(),
        contract_id: "approved_proposal".into(),
        format: ArtifactFormat::Json,
        file_path,
        checksum_sha256: None,
        size_bytes: None,
        provider: "test".into(),
        model: None,
        created_at: Utc::now(),
        is_pinned: true,
        report_kind: None,
        report_version: None,
        agent_execution_id: None,
    }
}

fn write_valid_rollout_contract_fixtures(workspace_root: &Path) {
    let fixtures = [
        ("docs/evidence/rollout-contract/operator-readback/p084-full-surface.fixture.json", br#"{"schema_version":"operator_readback_v1"}"#.as_slice()),
        ("docs/evidence/rollout-contract/negative/unsafe-path-and-command.json", br#"{"schema_version":"rollout_contract_v1"}"#.as_slice()),
        ("docs/evidence/rollout-contract/negative/p084-self-contract-missing-readback-field.json", br#"{"schema_version":"rollout_contract_v1"}"#.as_slice()),
    ];
    for (rel, body) in fixtures {
        let path = workspace_root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            std::fs::write(&path, body).unwrap();
        }
    }
}

fn valid_rollout_contract() -> serde_json::Value {
    serde_json::json!({
        "schema_version": ROLLOUT_CONTRACT_SCHEMA_VERSION,
        "applicability": "required",
        "gate_aliases": ["proposal-084", "p084"],
        "commands": { "allowlist": ["./scripts/test-gate.sh proposal-084"] },
        "migrations": { "not_applicable": true, "justification": "No migration required for this test contract." },
        "metrics": {
            "adoption_metric": "new_applicable_proposals_with_passing_rollout_contract_percent",
            "operational_metrics": ["rollout_contract_lint_total{proposal_id,status,failure_reason}"]
        },
        "readback_lanes": ["run_report", "mcp", "release_receipt", "graphql"],
        "readback_fields": REQUIRED_OPERATOR_READBACK_FIELDS,
        "readback_fixture": "docs/evidence/rollout-contract/operator-readback/p084-full-surface.fixture.json",
        "operator_report_fields": REQUIRED_OPERATOR_READBACK_FIELDS,
        "hold_conditions": [],
        "rollback_disposition": { "mode": "feature_flag_disable_or_enforcement_mode_permissive", "data_loss_risk": "none" },
        "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
        "negative_fixtures": { "unsafe_path_and_command": "docs/evidence/rollout-contract/negative/unsafe-path-and-command.json" }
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
    if let Some(m) = mode {
        record["mode"] = serde_json::json!(m);
    }
    record
}

fn test_effective_policy(enforcement_mode: RolloutContractEnforcementMode) -> EffectivePreflightPolicy {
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
    run.delivery_preflight_json = Some(serde_json::json!({
        ROLLOUT_PREFLIGHT_POLICY_KEY: {
            "enforcement_mode": audited_policy_record(Some("enforce"), Utc::now() + chrono::Duration::hours(1))
        }
    }).to_string());
}

async fn insert_test_command_journal(pool: &PgPool, id: &str, cmd: &str, principal_id: &str, class: &str) {
    pg_test_support::execute!(
        pool,
        "INSERT INTO command_journal (id, command_type, payload_json, result_status, run_id, created_at, caller_surface, caller_principal_id, caller_principal_class, caller_tool, request_id) VALUES ($1, $2, '{}', 'completed', NULL, $3, 'test', $4, $5, 'test', NULL)",
        id, cmd, Utc::now().to_rfc3339(), principal_id, class,
    );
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
    let failures = proposal_current_freeze_readiness_failures(
        &serde_json::to_vec(&proposal).unwrap(),
        &workspace.path().join(".chainworks/proposals/current/proposal.json"),
        workspace.path().to_string_lossy().as_ref(),
    ).unwrap();
    assert!(failures.is_empty(), "unexpected failures: {failures:?}");
}

#[tokio::test]
async fn terminal_failure_mode_uses_run_stamped_enforce_policy() {
    let ctx = TestCtx::enforced().await;
    assert_eq!(terminal_failure_enforcement_mode(&ctx.pool, &ctx.run).await, RolloutContractEnforcementMode::Enforce);
}

#[tokio::test]
async fn terminal_failure_mode_fails_closed_when_policy_parse_fails() {
    let mut ctx = TestCtx::new().await;
    ctx.run.delivery_preflight_json = Some("not json".into());
    assert_eq!(terminal_failure_enforcement_mode(&ctx.pool, &ctx.run).await, RolloutContractEnforcementMode::Enforce);
}

#[test]
fn pass_release_allows_under_enforce() {
    let eval = evaluate_terminal_check(stored_check(RolloutContractStatus::Pass, RolloutContractDecision::Release, RolloutContractEnforcementMode::Enforce));
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert!(!eval.would_block);
}

#[test]
fn failing_check_holds_under_enforce() {
    let eval = evaluate_terminal_check(stored_check(RolloutContractStatus::Fail, RolloutContractDecision::Hold, RolloutContractEnforcementMode::Enforce));
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
}

#[test]
fn failing_check_allows_but_marks_would_block_under_permissive() {
    let eval = evaluate_terminal_check(stored_check(RolloutContractStatus::Fail, RolloutContractDecision::Hold, RolloutContractEnforcementMode::Permissive));
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert!(eval.would_block);
}

#[test]
fn cancelled_check_holds_even_under_permissive() {
    let eval = evaluate_terminal_check(stored_check(RolloutContractStatus::Cancelled, RolloutContractDecision::Hold, RolloutContractEnforcementMode::Permissive));
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
}

#[tokio::test]
async fn missing_contract_record_allows_in_permissive_with_would_block() {
    let ctx = TestCtx::new().await;
    let check = upsert_missing_contract_check(&ctx.pool, &ctx.run, None, RolloutContractEnforcementMode::Permissive, 0).await.unwrap();
    let eval = evaluate_terminal_check(check);
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::MissingContract);
    assert_eq!(eval.check.decision, RolloutContractDecision::Hold);
    assert_eq!(eval.check.failure_reasons, vec!["missing_rollout_contract_check"]);
    assert!(eval.check.diagnostics.iter().any(|d| d == "metric:rollout_contract_permissive_dogfood_total{proposal_id=\"unknown\",status=\"missing_contract\",would_block=\"true\"}=1"));
}

#[tokio::test]
async fn missing_contract_holds_under_stamped_enforce_policy() {
    let ctx = TestCtx::enforced().await;
    let eval = ctx.preflight(None).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::MissingContract);
    assert_eq!(eval.check.enforcement_mode, RolloutContractEnforcementMode::Enforce);
    assert_eq!(eval.check.failure_reasons, vec!["missing_rollout_contract_check"]);
}

#[tokio::test]
async fn timeout_record_holds_under_enforce() {
    let ctx = TestCtx::new().await;
    let check = upsert_timeout_contract_check(&ctx.pool, &ctx.run, None, RolloutContractEnforcementMode::Enforce).await.unwrap();
    let eval = evaluate_terminal_check(check);
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::Timeout);
    assert_eq!(eval.check.decision, RolloutContractDecision::Hold);
    assert_eq!(eval.check.failure_reasons, vec!["rollout_contract_preflight_timeout"]);
    assert_eq!(eval.check.preflight_timeout_seconds, PREFLIGHT_TIMEOUT_SECONDS);
    assert!(eval.check.diagnostics.iter().any(|d| d == "metric:rollout_contract_run_start_block_total{proposal_id=\"unknown\",reason=\"rollout_contract_preflight_timeout\",enforcement_mode=\"enforce\"}=1"));
}

#[test]
fn preflight_retries_only_infrastructure_errors() {
    assert!(should_retry_preflight_error(&anyhow::anyhow!("upsert rollout_contract_checks: database is locked")));
    assert!(should_retry_preflight_error(&anyhow::anyhow!("write rollout contract check projection /tmp/run/readiness/rollout-contract-check.json")));
    assert!(!should_retry_preflight_error(&anyhow::anyhow!("parse delivery_preflight_json: expected value at line 1 column 1")));
    assert!(!should_retry_preflight_error(&anyhow::anyhow!("invalid_rollout_contract_sidecar: rollout_contract_sidecar must be a string")));
}

#[test]
fn rollout_contract_projection_path_uses_per_run_meta_root_when_available() {
    let mut run = test_run();
    run.chainworks_meta_root = Some(format!(".chainworks/runs/{}", run.id));
    assert_eq!(
        rollout_contract_check_projection_path(&run),
        Path::new(&run.workspace_root).join(run.chainworks_meta_root.as_deref().unwrap()).join("readiness").join("rollout-contract-check.json")
    );
}

#[test]
fn rollout_contract_projection_path_preserves_legacy_artifact_root_fallback() {
    let run = test_run();
    assert_eq!(
        rollout_contract_check_projection_path(&run),
        Path::new(&run.artifact_root).join("readiness").join("rollout-contract-check.json")
    );
}

#[tokio::test]
async fn retry_exhausted_record_holds_under_enforce_and_counts_attempts() {
    let ctx = TestCtx::new().await;
    let err = anyhow::anyhow!("upsert rollout_contract_checks: database is locked");
    let check = upsert_retry_exhausted_contract_check(&ctx.pool, &ctx.run, None, RolloutContractEnforcementMode::Enforce, PREFLIGHT_INFRA_RETRY_BACKOFF_MS.len() as i64, &err).await.unwrap();
    let eval = evaluate_terminal_check(check);
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::Fail);
    assert_eq!(eval.check.decision, RolloutContractDecision::Hold);
    assert_eq!(eval.check.failure_reasons, vec!["rollout_contract_preflight_retry_exhausted"]);
    assert_eq!(eval.check.retry_count, PREFLIGHT_INFRA_RETRY_BACKOFF_MS.len() as i64);
    assert!(eval.check.diagnostics.iter().any(|d| d == "metric:rollout_contract_retry_exhausted_total{proposal_id=\"unknown\",failure_class=\"infrastructure\"}=1"));
}

#[tokio::test]
async fn scheduling_time_waiver_allows_missing_contract_under_enforce() {
    let mut ctx = TestCtx::enforced().await;
    let mut waiver = audited_policy_record(None, Utc::now() + chrono::Duration::hours(1));
    waiver["state"] = serde_json::json!("active");
    waiver["decision"] = serde_json::json!("waive");
    insert_test_command_journal(&ctx.pool, waiver["audit_event_id"].as_str().unwrap(), "StartRun", waiver["principal_id"].as_str().unwrap(), "operator").await;
    ctx.run.delivery_preflight_json = Some(serde_json::json!({
        ROLLOUT_PREFLIGHT_POLICY_KEY: {
            "enforcement_mode": audited_policy_record(Some("enforce"), Utc::now() + chrono::Duration::hours(1)),
            "waiver": waiver
        }
    }).to_string());

    let eval = ctx.preflight(None).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert!(!eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::Waived);
    assert_eq!(eval.check.decision, RolloutContractDecision::Waive);
    assert_eq!(eval.check.enforcement_mode, RolloutContractEnforcementMode::Enforce);
    assert!(eval.check.waiver.is_some());
    let proj = ctx.read_projection();
    assert_eq!(proj["status"], "waived");
    assert_eq!(proj["decision"], "waive");
    assert!(proj["waiver"].is_object());
    assert!(eval.check.diagnostics.iter().any(|d| d == "metric:rollout_contract_waiver_total{proposal_id=\"unknown\",reason=\"scheduling_time_waiver\",waiver_state=\"active\"}=1"));
}

#[tokio::test]
async fn expired_scheduling_time_waiver_holds_under_enforce() {
    let mut ctx = TestCtx::enforced().await;
    let mut waiver = audited_policy_record(None, Utc::now() - chrono::Duration::hours(1));
    waiver["state"] = serde_json::json!("active");
    waiver["decision"] = serde_json::json!("waive");
    ctx.run.delivery_preflight_json = Some(serde_json::json!({
        ROLLOUT_PREFLIGHT_POLICY_KEY: {
            "enforcement_mode": audited_policy_record(Some("enforce"), Utc::now() + chrono::Duration::hours(1)),
            "waiver": waiver
        }
    }).to_string());

    let eval = ctx.preflight(None).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::Fail);
    assert_eq!(eval.check.decision, RolloutContractDecision::Hold);
    assert!(eval.check.failure_reasons.iter().any(|r| r.starts_with("expired_waiver:")));
}

#[tokio::test]
async fn cancellation_requested_holds_before_contract_linting() {
    let mut ctx = TestCtx::new().await;
    ctx.run.cancellation_requested_at = Some(Utc::now());
    let artifact = ctx.write_p084_contract(valid_rollout_contract());

    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::Cancelled);
    assert_eq!(eval.check.decision, RolloutContractDecision::Hold);
    assert_eq!(eval.check.failure_reasons, vec!["rollout_contract_preflight_cancelled"]);
    assert!(eval.check.diagnostics.iter().any(|d| d == "metric:rollout_contract_preflight_cancelled_total{proposal_id=\"proposal-084\",reason=\"rollout_contract_preflight_cancelled\"}=1"));
    let proj = ctx.read_projection();
    assert_eq!(proj["status"], "cancelled");
    assert_eq!(proj["decision"], "hold");
}

#[tokio::test]
async fn p084_self_contract_normalizes_to_run_start_rollout_contract() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "metrics": {
            "adoption_metric": { "name": "new_applicable_proposals_with_passing_rollout_contract_percent" },
            "operational_metrics": [
                "rollout_contract_lint_total{proposal_id,status,failure_reason}",
                "rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}"
            ]
        },
        "acceptance_criteria": [{ "id": "ac-006", "negative_fixture": "docs/evidence/rollout-contract/negative/p084-self-contract-missing-readback-field.json" }],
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
    }));

    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!(evaluate_terminal_check(check.clone()).action, RolloutContractPreflightAction::Allow);
    assert_eq!(check.status, RolloutContractStatus::Pass);
    assert_eq!(check.decision, RolloutContractDecision::Release);
    assert_eq!(check.rollback_disposition["mode"], "feature_flag_disable_or_enforcement_mode_permissive");
    assert_eq!(check.rollback_disposition["steps"], serde_json::json!(["Move enforcement mode through an audited mutation."]));
    assert!(check.diagnostics.iter().any(|d| d.contains("rollout_contract_v1 passed") && d.contains("#p084_self_contract")));
    assert!(check.diagnostics.iter().any(|d| d == "declared_operational_metric:rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}"));
}

#[tokio::test]
async fn inline_contract_creates_pass_record_before_enqueue() {
    let ctx = TestCtx::new().await;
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
    let artifact = ctx.write_p084_contract(contract);
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!(evaluate_terminal_check(check.clone()).action, RolloutContractPreflightAction::Allow);
    assert_eq!(check.status, RolloutContractStatus::Pass);
    assert_eq!(check.decision, RolloutContractDecision::Release);
    assert_eq!(check.proposal_id, "proposal-084");
    assert_eq!(check.proposal_revision_id, "p084-r5");
    assert!(check.failure_reasons.is_empty());
    assert_eq!(check.projection_integrity, ProjectionIntegrity::Valid);
    assert_eq!(check.cutover_policy_revision.as_deref(), Some("p084-cutover-v1"));
    assert!(check.diagnostics.iter().any(|d| d.contains("metric:rollout_contract_lint_total{proposal_id=\"proposal-084\",status=\"pass\",failure_reason=\"none\"}=1")));
    assert!(check.diagnostics.iter().any(|d| d.contains("metric:rollout_contract_enforcement_mode_total{proposal_id=\"proposal-084\",mode=\"enforce\"}=1")));
    assert!(check.diagnostics.iter().any(|d| d == "declared_operational_metric:rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}"));
}

#[tokio::test]
async fn legacy_inline_rollout_contract_alias_creates_pass_record() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/089-temp-artifact-inventory.md",
        "proposal_revision_id": "p089-r2",
        "inline_rollout_contract_v1": valid_rollout_contract()
    }));
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!(check.status, RolloutContractStatus::Pass);
    assert_eq!(check.decision, RolloutContractDecision::Release);
    assert!(check.diagnostics.iter().any(|d| d.contains("#inline_rollout_contract_v1")));
}

#[tokio::test]
async fn nested_rollout_contract_v1_under_rollout_creates_pass_record() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/089-temp-artifact-inventory.md",
        "proposal_revision_id": "p089-r13",
        "rollout": { "rollout_contract_v1": valid_rollout_contract() }
    }));
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!(check.status, RolloutContractStatus::Pass);
    assert_eq!(check.decision, RolloutContractDecision::Release);
    assert!(check.diagnostics.iter().any(|d| d.contains("#rollout.rollout_contract_v1")));
}

#[tokio::test]
async fn duplicate_rollout_contract_aliases_fail_closed_when_values_differ() {
    let ctx = TestCtx::new().await;
    let mut legacy = valid_rollout_contract();
    legacy["gate_aliases"] = serde_json::json!(["proposal-legacy"]);
    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/089-temp-artifact-inventory.md",
        "proposal_revision_id": "p089-r2",
        "rollout_contract_v1": valid_rollout_contract(),
        "inline_rollout_contract_v1": legacy
    }));
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!(check.status, RolloutContractStatus::Fail);
    assert_eq!(check.decision, RolloutContractDecision::Hold);
    assert!(check.failure_reasons.iter().any(|r| r.starts_with("duplicate_source:")));
}

#[tokio::test]
async fn cutover_policy_grandfathers_pre_cutover_runs_as_not_applicable() {
    let mut ctx = TestCtx::new().await;
    ctx.run.started_at = DateTime::parse_from_rfc3339("2026-05-01T23:59:00Z").unwrap().with_timezone(&Utc);
    let mut contract = valid_rollout_contract();
    contract["cutover_policy"] = serde_json::json!({
        "revision": "p084-cutover-v1",
        "enforcement_mode_at_cutover": "enforce",
        "applicable_to": "post_ready_implementation_starts",
        "grandfathered_rendering": "not_applicable",
        "effective_timestamp_iso8601": "2026-05-02T00:00:00Z"
    });
    let artifact = ctx.write_p084_contract(contract);
    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert!(!eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::NotApplicable);
    assert_eq!(eval.check.decision, RolloutContractDecision::NotApplicable);
    assert_eq!(eval.check.enforcement_mode, RolloutContractEnforcementMode::Enforce);
    assert!(eval.check.diagnostics.iter().any(|d| d == "rollout_contract_cutover_grandfathered_until=2026-05-02T00:00:00+00:00"));
}

#[tokio::test]
async fn invalid_inline_contract_creates_hold_record_under_enforce() {
    let ctx = TestCtx::new().await;
    let mut contract = valid_rollout_contract();
    contract["commands"]["allowlist"] = serde_json::json!(["./scripts/test-gate.sh proposal-084 && rm"]);
    let artifact = ctx.write_p084_contract(contract);
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    let eval = evaluate_terminal_check(check.clone());
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
    assert_eq!(check.status, RolloutContractStatus::Fail);
    assert_eq!(check.decision, RolloutContractDecision::Hold);
    assert!(check.failure_reasons.iter().any(|r| r.starts_with("unsafe_command:")));
    assert!(check.diagnostics.iter().any(|d| d.contains("metric:rollout_contract_run_start_block_total{proposal_id=\"proposal-084\"")));
}

fn lint_with_fixtures(mutate: impl FnOnce(&mut serde_json::Value)) -> RolloutContractLint {
    let dir = TempDir::new().unwrap();
    write_valid_rollout_contract_fixtures(dir.path());
    let mut contract = valid_rollout_contract();
    mutate(&mut contract);
    lint_rollout_contract(&contract, &dir.path().to_string_lossy())
}

#[test]
fn lint_rejects_control_characters_in_any_contract_string() {
    let lint = lint_with_fixtures(|c| {
        c["commands"]["allowlist"] = serde_json::json!(["./scripts/test-gate.sh proposal-084\u{0007}"]);
        c["metrics"]["adoption_metric"] = serde_json::json!("new_applicable_proposals\u{0008}_percent");
    });
    assert!(lint.failures.iter().any(|f| f.contains("control_characters: control character U+0007 in commands.allowlist[0]")));
    assert!(lint.failures.iter().any(|f| f.contains("control_characters: control character U+0008 in rollout_contract_v1.metrics.adoption_metric")));
}

#[test]
fn lint_rejects_public_extraction_failure_field() {
    let lint = lint_with_fixtures(|c| {
        c["p084_extraction_failures"] = serde_json::json!(["operator supplied"]);
    });
    assert!(lint.failures.iter().any(|f| f == "unknown_field: rollout_contract_v1.p084_extraction_failures is not allowed"));
}

#[test]
fn lint_accepts_hold_conditions_detail_string_map() {
    let lint = lint_with_fixtures(|c| {
        c["hold_conditions_detail"] = serde_json::json!({
            "missing_gate_alias": "Both aliases must run the same proof slice.",
            "missing_schema_proof": "Every referenced schema symbol needs proof."
        });
    });
    assert!(lint.failures.is_empty(), "hold_conditions_detail map should be valid: {:?}", lint.failures);
}

#[test]
fn lint_rejects_missing_readback_fixture_path() {
    let lint = lint_with_fixtures(|c| {
        c["readback_fixture"] = serde_json::json!("docs/evidence/rollout-contract/operator-readback/missing.json");
    });
    assert!(lint.failures.iter().any(|f| f.starts_with("missing_fixture_path: readback_fixture")));
}

#[test]
fn lint_rejects_missing_negative_fixture_path() {
    let lint = lint_with_fixtures(|c| {
        c["negative_fixtures"]["missing"] = serde_json::json!("docs/evidence/rollout-contract/negative/missing.json");
    });
    assert!(lint.failures.iter().any(|f| f.starts_with("missing_fixture_path: negative_fixtures.missing")));
}

#[test]
fn materialize_missing_rollout_fixture_placeholders_unblocks_declared_paths() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("docs/evidence/rollout-contract")).unwrap();
    let mut contract = valid_rollout_contract();
    contract["readback_fixture"] = serde_json::json!("docs/evidence/rollout-contract/operator-readback/p085-test-full-surface.fixture.json");
    contract["negative_fixtures"] = serde_json::json!({
        "missing_affordance_row": "docs/evidence/rollout-contract/negative/p085-test-missing-affordance-row.json"
    });
    let data = serde_json::to_vec(&serde_json::json!({
        "title": "P085 fixture materialization test",
        "proposal_revision_id": "p085-test-r1",
        "rollout_contract_v1": contract
    })).unwrap();
    let proposal_path = dir.path().join("proposal.json");
    let root = dir.path().to_string_lossy();

    let before = approved_proposal_rollout_contract_lint_failures(&data, &proposal_path, &root).unwrap();
    assert!(before.iter().any(|f| f.starts_with("missing_fixture_path: readback_fixture")));
    assert!(before.iter().any(|f| f.starts_with("missing_fixture_path: negative_fixtures.missing_affordance_row")));

    let materialized = materialize_missing_rollout_contract_fixture_placeholders(&data, &proposal_path, &root).unwrap();
    assert_eq!(materialized.len(), 2);
    assert!(dir.path().join("docs/evidence/rollout-contract/operator-readback/p085-test-full-surface.fixture.json").exists());
    assert!(dir.path().join("docs/evidence/rollout-contract/negative/p085-test-missing-affordance-row.json").exists());
    let after = approved_proposal_rollout_contract_lint_failures(&data, &proposal_path, &root).unwrap();
    assert!(after.is_empty(), "materialized placeholders should satisfy path presence without weakening schema lint: {after:?}");
}

#[tokio::test]
async fn policy_record_requires_operator_start_run_journal_entry() {
    let ctx = TestCtx::new().await;
    let audit_event_id = Uuid::new_v4().to_string();
    insert_test_command_journal(&ctx.pool, &audit_event_id, "RetryStage", "operator:test", "agent").await;
    let mut record = audited_policy_record(Some("permissive"), Utc::now() + chrono::Duration::hours(1));
    record["principal_id"] = serde_json::json!("operator:test");
    record["audit_event_id"] = serde_json::json!(audit_event_id);

    match validated_policy_record(&ctx.pool, &record, "enforcement_mode", Utc::now()).await.unwrap() {
        PolicyRecordValidation::Invalid(failures) => {
            assert!(failures.iter().any(|f| f.contains("must be a StartRun command")));
            assert!(failures.iter().any(|f| f.contains("principal class must be operator")));
        }
        PolicyRecordValidation::Valid(_) => panic!("non-operator non-StartRun policy passed"),
    }
}

#[tokio::test]
async fn oversized_approved_proposal_creates_bounded_hold_record_under_enforce() {
    let ctx = TestCtx::enforced().await;
    let proposal_path = ctx.dir.path().join("approved-proposal.json");
    std::fs::write(&proposal_path, vec![b' '; (MAX_ROLLOUT_CONTRACT_INPUT_BYTES + 1) as usize]).unwrap();
    let artifact = test_artifact(&ctx.run, proposal_path.to_string_lossy().to_string());

    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert_eq!(eval.check.status, RolloutContractStatus::Fail);
    assert_eq!(eval.check.failure_reasons, vec!["invalid_approved_proposal_artifact"]);
    assert!(eval.check.diagnostics.iter().any(|d| d.contains("read approved proposal artifact") && d.contains("exceeds") && d.len() < 1024));
}

#[tokio::test]
async fn preflight_writes_rollout_contract_check_projection() {
    let ctx = TestCtx::enforced().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    let proj = ctx.read_projection();
    assert_eq!(proj["schema_version"], "rollout_contract_check_v1");
    assert_eq!(proj["authoritative_record_id"], eval.check.id.to_string());
    assert_eq!(proj["status"], "pass");
    assert_eq!(proj["decision"], "release");
    assert_eq!(proj["projection_integrity"], "valid");
    assert_eq!(proj["timeouts"]["preflight_timeout_seconds"], PREFLIGHT_TIMEOUT_SECONDS);
    assert!(proj.get("preflight_timeout_seconds").is_none());
}

#[tokio::test]
async fn preflight_does_not_fail_when_projection_write_is_denied() {
    let mut ctx = TestCtx::enforced().await;
    ctx.run.chainworks_meta_root = Some("not-a-directory/run-meta".into());
    std::fs::write(ctx.dir.path().join("not-a-directory"), b"file").unwrap();
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert!(!eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::Pass);
}

#[tokio::test]
async fn concurrent_preflight_reuses_same_terminal_record() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let (first, second) = tokio::join!(
        implementation_run_start_rollout_contract_preflight(&ctx.pool, &ctx.run, Some(&artifact)),
        implementation_run_start_rollout_contract_preflight(&ctx.pool, &ctx.run, Some(&artifact)),
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.action, RolloutContractPreflightAction::Allow);
    assert_eq!(second.action, RolloutContractPreflightAction::Allow);
    assert_eq!(first.check.id, second.check.id);
    let terminal_count: i64 = pg_test_support::scalar!(
        &ctx.pool,
        "SELECT COUNT(*) FROM rollout_contract_checks WHERE run_id = $1 AND lifecycle_state = 'terminal'",
        ctx.run.id.inner().to_string(),
    );
    assert_eq!(terminal_count, 1);
}

#[tokio::test]
async fn missing_existing_projection_self_heals_from_authoritative_record() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let stored = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert!(!rollout_contract_check_projection_path(&ctx.run).exists());

    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert_eq!(eval.check.id, stored.id);
    assert_eq!(eval.check.status, RolloutContractStatus::Pass);
    assert_eq!(eval.check.projection_integrity, ProjectionIntegrity::Valid);
    let proj = ctx.read_projection();
    assert_eq!(proj["authoritative_record_id"], stored.id.to_string());
    assert_eq!(proj["status"], "pass");
    assert_eq!(proj["projection_integrity"], "valid");
}

#[tokio::test]
async fn terminal_check_is_not_reused_after_approved_proposal_hash_drift() {
    let ctx = TestCtx::enforced().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let first = ctx.preflight(Some(&artifact)).await;
    assert_eq!(first.action, RolloutContractPreflightAction::Allow);

    let mut changed = valid_rollout_contract();
    changed["commands"]["allowlist"] = serde_json::json!(["./scripts/test-gate.sh proposal-084 && rm"]);
    ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r6",
        "rollout_contract_v1": changed
    }));

    let second = ctx.preflight(Some(&artifact)).await;
    assert_ne!(first.check.id, second.check.id);
    assert_eq!(second.action, RolloutContractPreflightAction::Hold);
    assert!(second.would_block);
    assert_eq!(second.check.status, RolloutContractStatus::Stale);
    assert_eq!(second.check.failure_reasons, vec!["stale_rollout_contract_check_hash_drift"]);
    assert!(second.check.diagnostics.iter().any(|d| d.contains("proposal_content_hash")));
}

#[tokio::test]
async fn missing_contract_check_recomputes_after_approved_proposal_repair() {
    let ctx = TestCtx::enforced().await;
    let missing = ctx.preflight(None).await;
    assert_eq!(missing.action, RolloutContractPreflightAction::Hold);
    assert_eq!(missing.check.status, RolloutContractStatus::MissingContract);

    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let repaired = ctx.preflight(Some(&artifact)).await;
    assert_ne!(missing.check.id, repaired.check.id);
    assert_eq!(repaired.action, RolloutContractPreflightAction::Allow);
    assert_eq!(repaired.check.status, RolloutContractStatus::Pass);
    assert_eq!(repaired.check.decision, RolloutContractDecision::Release);
    assert_eq!(repaired.check.projection_integrity, ProjectionIntegrity::Valid);
}

#[tokio::test]
async fn stale_check_without_prior_green_recomputes_after_operator_repair() {
    let ctx = TestCtx::enforced().await;
    let missing = ctx.preflight(None).await;
    assert_eq!(missing.check.status, RolloutContractStatus::MissingContract);

    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let drift = current_contract_identity(&ctx.pool, &ctx.run, Some(&artifact)).await.unwrap().unwrap().drift_from(&missing.check).unwrap();
    let stale = upsert_hash_drift_contract_check(&ctx.pool, &missing.check, &drift, 0).await.unwrap();
    assert_eq!(stale.status, RolloutContractStatus::Stale);

    let repaired = ctx.preflight(Some(&artifact)).await;
    assert_ne!(stale.id, repaired.check.id);
    assert_eq!(repaired.action, RolloutContractPreflightAction::Allow);
    assert_eq!(repaired.check.status, RolloutContractStatus::Pass);
    assert_eq!(repaired.check.decision, RolloutContractDecision::Release);
    assert_eq!(repaired.check.projection_integrity, ProjectionIntegrity::Valid);
}

#[tokio::test]
async fn stale_hash_drift_with_prior_green_recomputes_on_next_preflight() {
    let ctx = TestCtx::enforced().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let first = ctx.preflight(Some(&artifact)).await;
    assert_eq!(first.action, RolloutContractPreflightAction::Allow);
    assert_eq!(first.check.status, RolloutContractStatus::Pass);

    ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r6",
        "rollout_contract_v1": valid_rollout_contract()
    }));
    let stale = ctx.preflight(Some(&artifact)).await;
    assert_eq!(stale.action, RolloutContractPreflightAction::Hold);
    assert_eq!(stale.check.status, RolloutContractStatus::Stale);
    assert_eq!(stale.check.failure_reasons, vec!["stale_rollout_contract_check_hash_drift"]);

    let reindexed = ctx.preflight(Some(&artifact)).await;
    assert_ne!(stale.check.id, reindexed.check.id);
    assert_eq!(reindexed.action, RolloutContractPreflightAction::Allow);
    assert_eq!(reindexed.check.status, RolloutContractStatus::Pass);
    assert_eq!(reindexed.check.decision, RolloutContractDecision::Release);
    assert_eq!(reindexed.check.proposal_revision_id, "p084-r6");
    assert_eq!(reindexed.check.projection_integrity, ProjectionIntegrity::Valid);
}

#[tokio::test]
async fn proposal_content_hash_is_derived_from_current_artifact_bytes() {
    let ctx = TestCtx::new().await;
    let mut artifact = ctx.write_p084_contract(valid_rollout_contract());
    let data = std::fs::read(ctx.dir.path().join(&artifact.file_path)).unwrap();
    artifact.checksum_sha256 = Some("deadbeef".into());

    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!(check.proposal_content_hash, format!("sha256:{:x}", sha2::Sha256::digest(&data)));
}

#[tokio::test]
async fn absolute_approved_proposal_artifact_path_holds_and_scrubs_diagnostic() {
    let ctx = TestCtx::new().await;
    let proposal_path = ctx.dir.path().join("approved-proposal.json");
    std::fs::write(&proposal_path, b"{}").unwrap();
    let mut artifact = test_artifact(&ctx.run, "approved-proposal.json".into());
    artifact.file_path = proposal_path.to_string_lossy().to_string();

    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!(check.status, RolloutContractStatus::Fail);
    assert_eq!(check.failure_reasons, vec!["unsafe_approved_proposal_artifact_path"]);
    assert_eq!(check.redaction_state, "partial");
    assert!(check.diagnostics.iter().any(|d| d.contains("<workspace>")));
}

#[test]
fn default_enforcement_mode_fails_closed_without_operator_policy() {
    assert_eq!(default_rollout_contract_enforcement_mode(), RolloutContractEnforcementMode::Enforce);
}

#[test]
fn bounded_rollout_contract_input_rejects_oversized_files() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("oversized.json");
    std::fs::write(&path, vec![b' '; (MAX_ROLLOUT_CONTRACT_INPUT_BYTES + 1) as usize]).unwrap();
    let err = read_bounded_rollout_contract_input(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("exceeds"));
}

#[cfg(unix)]
#[tokio::test]
async fn sidecar_symlink_escape_creates_hold_record() {
    let ctx = TestCtx::enforced().await;
    let fixture_dir = ctx.dir.path().join("docs/evidence/rollout-contract");
    std::fs::create_dir_all(&fixture_dir).unwrap();
    let outside = ctx.dir.path().join("outside-sidecar.json");
    std::fs::write(&outside, serde_json::to_vec(&valid_rollout_contract()).unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, fixture_dir.join("sidecar.json")).unwrap();

    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/084-executable-rollout-gates-and-observability-contract.md",
        "proposal_revision_id": "p084-r5",
        "rollout_contract_sidecar": "docs/evidence/rollout-contract/sidecar.json"
    }));
    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert_eq!(eval.check.status, RolloutContractStatus::Fail);
    assert!(eval.check.failure_reasons.iter().any(|r| r.contains("unsafe_path")));
}

#[tokio::test]
async fn tampered_existing_projection_holds_under_enforce() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    write_rollout_contract_check_projection(&ctx.run, &check).unwrap();

    let proj_path = rollout_contract_check_projection_path(&ctx.run);
    let mut proj = ctx.read_projection();
    proj["status"] = serde_json::json!("pass_but_modified");
    std::fs::write(&proj_path, serde_json::to_vec(&proj).unwrap()).unwrap();

    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Hold);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::TamperDetected);
    assert_eq!(eval.check.projection_integrity, ProjectionIntegrity::TamperDetected);
    assert_eq!(eval.check.failure_reasons, vec!["tamper_detected_rollout_contract_projection"]);
    assert!(eval.check.diagnostics.iter().any(|d| d == "metric:rollout_contract_tamper_or_stale_projection_total{proposal_id=\"proposal-084\",projection_integrity=\"tamper_suspect\"}=1"));
    let rewritten = ctx.read_projection();
    assert_eq!(rewritten["status"], "tamper_detected");
    assert_eq!(rewritten["projection_integrity"], "tamper_detected");
}

#[tokio::test]
async fn stale_existing_projection_allows_but_marks_would_block_under_permissive() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let first = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Permissive).await;
    write_rollout_contract_check_projection(&ctx.run, &first).unwrap();

    let replacement = UpsertRolloutContractCheck {
        id: Uuid::new_v4(),
        run_id: first.run_id,
        proposal_id: first.proposal_id.clone(),
        proposal_revision_id: first.proposal_revision_id.clone(),
        proposal_content_hash: first.proposal_content_hash.clone(),
        contract_object_hash: first.contract_object_hash.clone(),
        content_snapshot_id: first.content_snapshot_id.clone(),
        checker_version: first.checker_version.clone(),
        status: RolloutContractStatus::Pass,
        decision: RolloutContractDecision::Release,
        lifecycle_state: RolloutContractLifecycleState::Terminal,
        enforcement_mode: RolloutContractEnforcementMode::Permissive,
        failure_reasons: vec![],
        diagnostics: vec!["replacement authoritative record".into()],
        waiver: None,
        rollback_disposition: first.rollback_disposition.clone(),
        projection_integrity: ProjectionIntegrity::Valid,
        cutover_policy_revision: None,
        redaction_state: "none".into(),
        retry_count: 0,
        preflight_timeout_seconds: 45,
    };
    rollout_contract_checks::upsert_rollout_contract_check(
        &ctx.pool,
        &replacement,
        first.updated_at + chrono::Duration::seconds(1),
    ).await.unwrap();

    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!(eval.action, RolloutContractPreflightAction::Allow);
    assert!(eval.would_block);
    assert_eq!(eval.check.status, RolloutContractStatus::Stale);
    assert_eq!(eval.check.projection_integrity, ProjectionIntegrity::Stale);
    assert_eq!(eval.check.failure_reasons, vec!["stale_rollout_contract_projection"]);
    assert!(eval.check.diagnostics.iter().any(|d| d == "metric:rollout_contract_tamper_or_stale_projection_total{proposal_id=\"proposal-084\",projection_integrity=\"stale\"}=1"));
}

#[tokio::test]
async fn p117_readback_uses_saved_transport_and_one_accepted_generation() {
    let dir = TempDir::new().unwrap();
    let pool = crate::pg_fixture::registered("").await.unwrap();
    for mode in ["versioned_api", "files"] {
        let mut run = test_run();
        run.workflow_snapshot_json = Some(serde_json::json!({"workflow":{"execution":{"artifact_transport":mode}}}).to_string());
        db::repos::ideas::insert(&pool, &domain::idea::Idea {
            id: run.idea_id, title: "P117 readback".into(), body: "fixture".into(),
            workspace_root_path: None, project_key: None,
            status: domain::idea::IdeaStatus::Active, created_at: Utc::now(), archived_at: None,
        }).await.unwrap();
        db::repos::runs::insert(&pool, &run).await.unwrap();
        let stage = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO stage_executions(id,run_id,stage_id,label,status,started_at) VALUES ($1,$2,'presentation','presentation','running','2026-12-10T00:00:00Z')")
            .bind(&stage).bind(run.id.to_string()).execute(&pool).await.unwrap();
        for base in 0..2 {
            db::repos::workflow_outputs::commit(&pool, &db::repos::workflow_outputs::CommitOutputs {
                run_id: run.id, stage_execution_id: &stage, agent_execution_id: None,
                expected_generation: base, idempotency_key: &format!("readback-{base}"), inputs: &[],
                outputs: &std::collections::BTreeMap::from([("proof".into(), format!("proof-{base}"))]),
            }).await.unwrap();
        }
        let mut check = stored_check(RolloutContractStatus::Pass, RolloutContractDecision::Release, RolloutContractEnforcementMode::Enforce);
        check.run_id = run.id.inner();
        check.proposal_id = "p117".into();
        check.cutover_policy_revision = Some("p117-versioned-workflow-api-v1".into());
        for lane in ["run_report", "mcp", "release_receipt", "graphql"] {
            let got = rollout_contract_readback_for_lane(&pool, run.id, &check, lane).await.unwrap();
            let (transport, input, accepted, behavior, cutover, missing) = if lane == "graphql" {
                ("artifactTransport", "inputGeneration", "acceptedGeneration", "p117BehavioralGateStatus", "p117FullCutoverStatus", "p117MissingProofs")
            } else {
                ("artifact_transport", "input_generation", "accepted_generation", "p117_behavioral_gate_status", "p117_full_cutover_status", "p117_missing_proofs")
            };
            assert_eq!(got[transport], mode, "{lane}: transport must come from the saved run");
            assert_eq!(got[input], 1);
            assert_eq!(got[accepted], 2);
            assert_eq!(got[behavior], "not_run", "a valid declaration cannot attest runtime tests");
            assert_eq!(got[cutover], "hold");
            assert!(got[missing].as_array().unwrap().iter().any(|v| v == "E1"));
        }
    }
    pool.close().await;
}

#[tokio::test]
async fn review_context_approved_sidecar_passes_real_enforce_preflight() {
    let dir = TempDir::new().unwrap();
    let pool = crate::pg_fixture::registered("").await.unwrap();
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().into_owned();
    run.artifact_root = dir.path().join("artifacts").to_string_lossy().into_owned();
    apply_enforce_policy(&mut run);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for name in [
        "docs/evidence/rollout-contract/review-context/rollout-contract.json",
        "docs/evidence/rollout-contract/review-context/operator-readback.fixture.json",
        "docs/evidence/rollout-contract/review-context/failure-cases.fixture.json",
    ] {
        let dest = dir.path().join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::copy(root.join(name), dest).unwrap();
    }
    assert!(!dir.path().join("docs/proposals").exists());
    let proposal_path = dir.path().join("approved.json");
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().into_owned());
    for sidecar in [
        "docs/evidence/rollout-contract/review-context/rollout-contract.json",
        // A frozen payload remains valid after its proposal is retired.
        "docs/proposals/113/rollout-contract.json",
    ] {
        let proposal = serde_json::json!({
            "proposal_id": "review-context",
            "proposal_revision_id": "review-context-enforce-fixture",
            "rollout_contract_sidecar": sidecar,
        });
        std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
        let check = upsert_linted_contract_check(&pool, &run, &artifact, &test_effective_policy(RolloutContractEnforcementMode::Enforce), 0).await.unwrap().unwrap();
        assert_eq!(check.status, RolloutContractStatus::Pass, "{sidecar}: {:?}", check.failure_reasons);
        assert_eq!(check.decision, RolloutContractDecision::Release);
        assert_eq!(evaluate_terminal_check(check).action, RolloutContractPreflightAction::Allow);
    }
    // Missing the actual declared fixture cannot stay a green scheduling
    // preflight under enforce, including through the compatibility alias.
    std::fs::remove_file(dir.path().join("docs/evidence/rollout-contract/review-context/failure-cases.fixture.json")).unwrap();
    let check = upsert_linted_contract_check(&pool, &run, &artifact, &test_effective_policy(RolloutContractEnforcementMode::Enforce), 0).await.unwrap().unwrap();
    assert_eq!(check.status, RolloutContractStatus::Fail);
    assert_eq!(check.decision, RolloutContractDecision::Hold);
    assert_eq!(evaluate_terminal_check(check).action, RolloutContractPreflightAction::Hold);
}

#[test]
fn review_context_retired_sidecar_alias_is_exact_and_preserves_safety() {
    let dir = TempDir::new().unwrap();
    let canonical = dir.path().join("docs/evidence/rollout-contract/review-context/rollout-contract.json");
    std::fs::create_dir_all(canonical.parent().unwrap()).unwrap();
    let expected = valid_rollout_contract();
    std::fs::write(&canonical, serde_json::to_vec(&expected).unwrap()).unwrap();
    let proposal_path = dir.path().join("approved.json");
    let workspace = dir.path().to_str().unwrap();
    let load = |sidecar: &str| {
        extract_rollout_contract_source(
            &serde_json::json!({"rollout_contract_sidecar": sidecar}),
            &proposal_path,
            workspace,
        ).unwrap().unwrap()
    };
    let legacy = "docs/proposals/113/rollout-contract.json";
    let loaded = load(legacy);
    assert!(loaded.extraction_failures.is_empty());
    assert_eq!(loaded.contract, expected);
    assert_eq!(loaded.source, legacy);
    for lookalike in [
        "docs/proposals/113/other.json",
        "docs/proposals/113/rollout-contract.json.bak",
        "docs/proposals/113/../113/rollout-contract.json",
    ] {
        assert!(!load(lookalike).extraction_failures.is_empty(), "{lookalike}");
    }
    // Existing workspaces keep their own frozen declaration. A moved
    // canonical declaration must not replace an explicitly present legacy
    // contract, including when that workspace has no canonical asset.
    let legacy_path = dir.path().join(legacy);
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    let mut legacy_contract = expected.clone();
    legacy_contract["operator_message"] = serde_json::json!("Workspace-specific legacy contract");
    std::fs::write(&legacy_path, serde_json::to_vec(&legacy_contract).unwrap()).unwrap();
    assert_eq!(load(legacy).contract, legacy_contract);
    std::fs::remove_file(&canonical).unwrap();
    let loaded = load(legacy);
    assert!(loaded.extraction_failures.is_empty());
    assert_eq!(loaded.contract, legacy_contract);
    std::fs::write(&canonical, serde_json::to_vec(&expected).unwrap()).unwrap();
    std::fs::write(&legacy_path, b"invalid legacy JSON").unwrap();
    assert!(!load(legacy).extraction_failures.is_empty());
    std::fs::remove_file(&legacy_path).unwrap();
    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("rollout-contract.json");
        std::fs::write(&target, serde_json::to_vec(&legacy_contract).unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &legacy_path).unwrap();
        assert!(!load(legacy).extraction_failures.is_empty());
        std::fs::remove_file(&legacy_path).unwrap();
        std::os::unix::fs::symlink(outside.path().join("missing.json"), &legacy_path).unwrap();
        assert!(!load(legacy).extraction_failures.is_empty());
        std::fs::remove_file(&legacy_path).unwrap();
        std::fs::remove_dir(legacy_path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.path(), legacy_path.parent().unwrap()).unwrap();
        assert!(!load(legacy).extraction_failures.is_empty());
        std::fs::remove_file(legacy_path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.path().join("missing-directory"), legacy_path.parent().unwrap()).unwrap();
        assert!(!load(legacy).extraction_failures.is_empty());
        std::fs::remove_file(legacy_path.parent().unwrap()).unwrap();
        std::fs::write(legacy_path.parent().unwrap(), b"not a directory").unwrap();
        assert!(!load(legacy).extraction_failures.is_empty());
        std::fs::remove_file(legacy_path.parent().unwrap()).unwrap();
    }
    std::fs::remove_file(&canonical).unwrap();
    assert!(!load(legacy).extraction_failures.is_empty());
    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("rollout-contract.json");
        std::fs::write(&target, serde_json::to_vec(&expected).unwrap()).unwrap();
        std::os::unix::fs::symlink(target, &canonical).unwrap();
        assert!(!load(legacy).extraction_failures.is_empty());
    }
}

#[tokio::test]
async fn review_storage_approved_sidecar_enforce_preflight_and_four_lane_parity() {
    let dir = TempDir::new().unwrap();
    let pool = crate::pg_fixture::registered("").await.unwrap();
    crate::pg_fixture::require_postgres(&pool)
        .await
        .unwrap();
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().into_owned();
    run.artifact_root = dir.path().join("artifacts").to_string_lossy().into_owned();
    apply_enforce_policy(&mut run);

    let idea_id = IdeaId::new();
    db::repos::ideas::insert(
        &pool,
        &domain::idea::Idea {
            id: idea_id,
            title: "P115".into(),
            body: "review-storage".into(),
            workspace_root_path: None,
            project_key: None,
            status: domain::idea::IdeaStatus::Active,
            created_at: Utc::now(),
            archived_at: None,
        },
    )
    .await
    .unwrap();
    let mut persisted_run = run.clone();
    persisted_run.idea_id = idea_id;
    db::repos::runs::insert(&pool, &persisted_run)
        .await
        .unwrap();
    let run = persisted_run;

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for name in [
        "docs/evidence/rollout-contract/review-storage/rollout-contract.json",
        "docs/evidence/rollout-contract/review-storage/operator-readback.fixture.json",
        "docs/evidence/rollout-contract/review-storage/failure-cases.fixture.json",
    ] {
        let dest = dir.path().join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::copy(root.join(name), dest).unwrap();
    }

    // 1. Missing contract holds under enforce with 4-lane parity.
    let missing_eval = implementation_run_start_rollout_contract_preflight(&pool, &run, None)
        .await
        .unwrap();
    assert_eq!(missing_eval.action, RolloutContractPreflightAction::Hold);
    assert_eq!(missing_eval.check.status, RolloutContractStatus::MissingContract);
    assert_eq!(missing_eval.check.decision, RolloutContractDecision::Hold);
    for lane in ["run_report", "mcp", "release_receipt", "graphql"] {
        let readback = rollout_contract_readback_for_lane(&pool, run.id, &missing_eval.check, lane)
            .await
            .unwrap();
        if lane == "graphql" {
            assert_eq!(readback["status"], "missing_contract");
            assert_eq!(readback["backendDecision"], "hold");
            assert_eq!(readback["sourceLane"], "graphql");
        } else {
            assert_eq!(readback["status"], "missing_contract");
            assert_eq!(readback["backend_decision"], "hold");
            assert_eq!(readback["source_lane"], lane);
        }
    }

    // 2. Valid review-storage sidecar passes enforce preflight with admissions closed and 15 P115 fields in all 4 lanes.
    let proposal = serde_json::json!({
        "proposal_id": "review-storage",
        "proposal_revision_id": "review-storage-enforce-fixture",
        "rollout_contract_sidecar": "docs/evidence/rollout-contract/review-storage/rollout-contract.json"
    });
    let proposal_path = dir.path().join("approved.json");
    std::fs::write(&proposal_path, serde_json::to_vec(&proposal).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().into_owned());

    let pass_eval = implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact))
        .await
        .unwrap();
    assert_eq!(
        pass_eval.action,
        RolloutContractPreflightAction::Allow,
        "{:?}",
        pass_eval.check.failure_reasons
    );
    assert_eq!(pass_eval.check.status, RolloutContractStatus::Pass);
    assert_eq!(pass_eval.check.decision, RolloutContractDecision::Release);

    assert_eq!(
        pass_eval.check.cutover_policy_revision.as_deref(),
        Some("review-storage-postgresql-only-v6")
    );
    let mut by_revision = pass_eval.check.clone();
    by_revision.proposal_id = "custom-approved-proposal".into();
    assert!(is_review_storage_rollout_contract(&by_revision));
    by_revision.cutover_policy_revision = Some("review-storage-postgresql-only-v3".into());
    assert!(is_review_storage_rollout_contract(&by_revision));
    by_revision.cutover_policy_revision = Some("review-storage-postgresql-only-v2".into());
    assert!(is_review_storage_rollout_contract(&by_revision));
    by_revision.cutover_policy_revision = Some("review-storage-placement-v1".into());
    assert!(is_review_storage_rollout_contract(&by_revision));
    by_revision.cutover_policy_revision = None;
    assert!(!is_review_storage_rollout_contract(&by_revision));

    for lane in ["run_report", "mcp", "release_receipt", "graphql"] {
        let readback = rollout_contract_readback_for_lane(&pool, run.id, &pass_eval.check, lane)
            .await
            .unwrap();
        if lane == "graphql" {
            assert_eq!(readback["status"], "pass");
            assert_eq!(readback["backendDecision"], "release");
            assert_eq!(readback["sourceLane"], "graphql");
            assert_eq!(readback["storageBackend"], "postgresql_v1");
            assert_eq!(readback["routeEpoch"], 1);
            assert_eq!(readback["routeAdmissionState"], "open");
            assert_eq!(readback["newPostgresqlAdmissionEnabled"], false);
            assert_eq!(readback["historySearchAdmissionEnabled"], false);
            assert_eq!(readback["nativeBehavioralGateStatus"], "not_run");
            assert_eq!(readback["placementTrialStatus"], "not_run");
            for field in REVIEW_STORAGE_READBACK_FIELDS {
                let camel = review_storage_readback_camel_key(field);
                assert!(
                    readback.as_object().unwrap().contains_key(camel),
                    "graphql lane missing {camel}"
                );
            }
        } else {
            assert_eq!(readback["status"], "pass");
            assert_eq!(readback["backend_decision"], "release");
            assert_eq!(readback["source_lane"], lane);
            assert_eq!(readback["storage_backend"], "postgresql_v1");
            assert_eq!(readback["route_epoch"], 1);
            assert_eq!(readback["route_admission_state"], "open");
            assert_eq!(readback["new_postgresql_admission_enabled"], false);
            assert_eq!(readback["history_search_admission_enabled"], false);
            assert_eq!(readback["native_behavioral_gate_status"], "not_run");
            assert_eq!(readback["placement_trial_status"], "not_run");
            for field in REVIEW_STORAGE_READBACK_FIELDS {
                assert!(
                    readback.as_object().unwrap().contains_key(*field),
                    "{lane} lane missing {field}"
                );
            }
        }
    }

    // Reject stale evidence and even a same-revision sidecar with different bytes.
    let declaration = dir.path().join(proposal["rollout_contract_sidecar"].as_str().unwrap());
    let approved = std::fs::read_to_string(&declaration).unwrap();
    for changed in [
        approved.replace("review-storage-postgresql-only-v6","review-storage-postgresql-only-v5"),
        approved.replace("review-storage-postgresql-only-v6","review-storage-postgresql-only-v4"),
        format!("{approved} "),
    ] {
        std::fs::write(&declaration, changed).unwrap();
        let check = upsert_linted_contract_check(
            &pool, &run, &artifact,
            &test_effective_policy(RolloutContractEnforcementMode::Enforce), 0,
        ).await.unwrap().unwrap();
        assert!(check.failure_reasons.iter().any(|r| r.contains("review_storage_declaration_mismatch")));
        assert_eq!(evaluate_terminal_check(check).action, RolloutContractPreflightAction::Hold);
    }
    std::fs::write(&declaration, &approved).unwrap();

    // 3. Invalid negative fixture holds under enforce with 4-lane parity.
    let neg_path = dir.path().join("docs/evidence/rollout-contract/review-storage/failure-cases.fixture.json");
    std::fs::write(&neg_path, b"{not valid json").unwrap();
    let invalid_check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(invalid_check.status, RolloutContractStatus::Fail);
    assert_eq!(invalid_check.decision, RolloutContractDecision::Hold);
    assert!(invalid_check
        .failure_reasons
        .iter()
        .any(|r| r.contains("invalid_fixture_json")));
    assert_eq!(
        evaluate_terminal_check(invalid_check.clone()).action,
        RolloutContractPreflightAction::Hold
    );
    for lane in ["run_report", "mcp", "release_receipt", "graphql"] {
        let readback = rollout_contract_readback_for_lane(&pool, run.id, &invalid_check, lane)
            .await
            .unwrap();
        if lane == "graphql" {
            assert_eq!(readback["status"], "fail");
            assert_eq!(readback["backendDecision"], "hold");
            assert_eq!(readback["newPostgresqlAdmissionEnabled"], false);
            assert_eq!(readback["historySearchAdmissionEnabled"], false);
        } else {
            assert_eq!(readback["status"], "fail");
            assert_eq!(readback["backend_decision"], "hold");
            assert_eq!(readback["new_postgresql_admission_enabled"], false);
            assert_eq!(readback["history_search_admission_enabled"], false);
        }
    }

    // 4. Missing negative fixture holds under enforce with 4-lane parity.
    std::fs::remove_file(&neg_path).unwrap();
    let missing_neg_check = upsert_linted_contract_check(
        &pool,
        &run,
        &artifact,
        &test_effective_policy(RolloutContractEnforcementMode::Enforce),
        0,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(missing_neg_check.status, RolloutContractStatus::Fail);
    assert_eq!(missing_neg_check.decision, RolloutContractDecision::Hold);
    assert!(missing_neg_check
        .failure_reasons
        .iter()
        .any(|r| r.contains("missing_fixture_path")));
    assert_eq!(
        evaluate_terminal_check(missing_neg_check).action,
        RolloutContractPreflightAction::Hold
    );
}
