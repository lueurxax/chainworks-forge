// boundary-no-op: Wave N test-only compression; no boundary contract changes.
use super::*;
use db::repos::rollout_contract_checks::{RolloutContractEnforcementMode, RolloutContractLifecycleState};
use domain::{
    artifact::ArtifactFormat,
    ids::{ArtifactId, IdeaId, RunId},
    run::RunStatus,
};
use std::path::Path;
use tempfile::TempDir;

const LANES: [&str; 4] = ["run_report", "mcp", "release_receipt", "graphql"];
const P084_PROPOSAL: &str = "docs/proposals/084-executable-rollout-gates-and-observability-contract.md";
const READBACK_FIXTURE: &str = "control-plane/contracts/rollout/operator-readback/p084-full-surface.fixture.json";
const UNSAFE_FIXTURE: &str = "control-plane/contracts/rollout/negative/unsafe-path-and-command.json";

struct TestCtx {
    dir: TempDir,
    pool: PgPool,
    run: Run,
}

impl TestCtx {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let url = dir.path().join("test.db").display().to_string();
        let pool = crate::pg_fixture::open(&url).await.unwrap();
        db::writer::register_shared_writer(&pool, Arc::new(db::writer::DbWriter::new(pool.clone())))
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
        self.write_proposal(&p084_proposal("p084-r5", contract))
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

    fn set_waiver_policy(&mut self, expires_at: DateTime<Utc>) -> serde_json::Value {
        let mut waiver = audited_policy_record(None, expires_at);
        waiver["state"] = serde_json::json!("active");
        waiver["decision"] = serde_json::json!("waive");
        self.run.delivery_preflight_json = Some(serde_json::json!({
            ROLLOUT_PREFLIGHT_POLICY_KEY: {
                "enforcement_mode": audited_policy_record(Some("enforce"), Utc::now() + chrono::Duration::hours(1)),
                "waiver": waiver,
            }
        }).to_string());
        waiver
    }
}

fn p084_proposal(revision: &str, contract: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "source_proposal": P084_PROPOSAL,
        "proposal_revision_id": revision,
        "rollout_contract_v1": contract,
    })
}

fn cutover_policy() -> serde_json::Value {
    serde_json::json!({
        "revision": "p084-cutover-v1",
        "enforcement_mode_at_cutover": "enforce",
        "applicable_to": "post_ready_implementation_starts",
        "grandfathered_rendering": "not_applicable",
        "effective_timestamp_iso8601": "2026-05-02T00:00:00Z",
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
        (READBACK_FIXTURE, br#"{"schema_version":"operator_readback_v1"}"#.as_slice()),
        (UNSAFE_FIXTURE, br#"{"schema_version":"rollout_contract_v1"}"#.as_slice()),
        ("control-plane/contracts/rollout/negative/p084-self-contract-missing-readback-field.json", br#"{"schema_version":"rollout_contract_v1"}"#.as_slice()),
    ];
    for (rel, body) in fixtures {
        let path = workspace_root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            std::fs::write(&path, body).unwrap();
        }
    }
}

fn copy_evidence_fixtures(dest_root: &Path, subdir: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for file in ["rollout-contract.json", "operator-readback.fixture.json", "failure-cases.fixture.json"] {
        let rel = format!("control-plane/contracts/rollout/{subdir}/{file}");
        let dest = dest_root.join(&rel);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::copy(root.join(rel), dest).unwrap();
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
            "operational_metrics": ["rollout_contract_lint_total{proposal_id,status,failure_reason}"],
        },
        "readback_lanes": ["run_report", "mcp", "release_receipt", "graphql"],
        "readback_fields": REQUIRED_OPERATOR_READBACK_FIELDS,
        "readback_fixture": READBACK_FIXTURE,
        "operator_report_fields": REQUIRED_OPERATOR_READBACK_FIELDS,
        "hold_conditions": [],
        "rollback_disposition": { "mode": "feature_flag_disable_or_enforcement_mode_permissive", "data_loss_risk": "none" },
        "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
        "negative_fixtures": { "unsafe_path_and_command": UNSAFE_FIXTURE },
    })
}

fn audited_policy_record(mode: Option<&str>, expires_at: DateTime<Utc>) -> serde_json::Value {
    let mut record = serde_json::json!({
        "authorized": true,
        "principal_id": "operator:test",
        "audit_event_id": Uuid::new_v4().to_string(),
        "reason_code": "p084_test_policy",
        "expires_at": expires_at.to_rfc3339(),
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
            "enforcement_mode": audited_policy_record(Some("enforce"), Utc::now() + chrono::Duration::hours(1)),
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

fn assert_eval(
    eval: &RolloutContractPreflightEvaluation,
    action: RolloutContractPreflightAction,
    would_block: bool,
    status: RolloutContractStatus,
    decision: RolloutContractDecision,
) {
    assert_eq!(
        (&eval.action, eval.would_block, &eval.check.status, &eval.check.decision),
        (&action, would_block, &status, &decision),
    );
}

fn assert_has_diag(check: &StoredRolloutContractCheck, expected: &str) {
    assert!(check.diagnostics.iter().any(|d| d == expected), "missing diagnostic {expected:?} in {:?}", check.diagnostics);
}

async fn registered_run_dir() -> (TempDir, PgPool, Run) {
    let dir = TempDir::new().unwrap();
    let pool = crate::pg_fixture::registered("").await.unwrap();
    let mut run = test_run();
    run.workspace_root = dir.path().to_string_lossy().into_owned();
    run.artifact_root = dir.path().join("artifacts").to_string_lossy().into_owned();
    apply_enforce_policy(&mut run);
    (dir, pool, run)
}

async fn insert_idea(pool: &PgPool, id: IdeaId, title: &str, body: &str) {
    db::repos::ideas::insert(pool, &domain::idea::Idea {
        id, title: title.into(), body: body.into(), workspace_root_path: None, project_key: None,
        status: domain::idea::IdeaStatus::Active, created_at: Utc::now(), archived_at: None,
    }).await.unwrap();
}

#[test]
fn proposal_current_prompt_example_passes_freeze_readiness() {
    let workspace = TempDir::new().unwrap();
    std::fs::create_dir_all(workspace.path().join("control-plane/contracts/rollout")).unwrap();
    let proposal = serde_json::json!({
        "schema_version": "proposal_document_v1",
        "proposal_id": "NNN",
        "proposal_revision_id": "pNNN-r1",
        "rollout_contract_v1": proposal_current_freeze_readiness_prompt_example(),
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
    assert_eq!((eval.action, eval.would_block), (RolloutContractPreflightAction::Allow, false));
}

#[test]
fn failing_check_holds_under_enforce() {
    let eval = evaluate_terminal_check(stored_check(RolloutContractStatus::Fail, RolloutContractDecision::Hold, RolloutContractEnforcementMode::Enforce));
    assert_eq!((eval.action, eval.would_block), (RolloutContractPreflightAction::Hold, true));
}

#[test]
fn failing_check_allows_but_marks_would_block_under_permissive() {
    let eval = evaluate_terminal_check(stored_check(RolloutContractStatus::Fail, RolloutContractDecision::Hold, RolloutContractEnforcementMode::Permissive));
    assert_eq!((eval.action, eval.would_block), (RolloutContractPreflightAction::Allow, true));
}

#[test]
fn cancelled_check_holds_even_under_permissive() {
    let eval = evaluate_terminal_check(stored_check(RolloutContractStatus::Cancelled, RolloutContractDecision::Hold, RolloutContractEnforcementMode::Permissive));
    assert_eq!((eval.action, eval.would_block), (RolloutContractPreflightAction::Hold, true));
}

#[tokio::test]
async fn missing_contract_record_allows_in_permissive_with_would_block() {
    let ctx = TestCtx::new().await;
    let check = upsert_missing_contract_check(&ctx.pool, &ctx.run, None, RolloutContractEnforcementMode::Permissive, 0).await.unwrap();
    let eval = evaluate_terminal_check(check);
    assert_eval(&eval, RolloutContractPreflightAction::Allow, true, RolloutContractStatus::MissingContract, RolloutContractDecision::Hold);
    assert_eq!(eval.check.failure_reasons, vec!["missing_rollout_contract_check"]);
    assert_has_diag(&eval.check, "metric:rollout_contract_permissive_dogfood_total{proposal_id=\"unknown\",status=\"missing_contract\",would_block=\"true\"}=1");
}

#[tokio::test]
async fn missing_contract_holds_under_stamped_enforce_policy() {
    let ctx = TestCtx::enforced().await;
    let eval = ctx.preflight(None).await;
    assert_eq!((&eval.action, eval.would_block, &eval.check.status, &eval.check.enforcement_mode), (&RolloutContractPreflightAction::Hold, true, &RolloutContractStatus::MissingContract, &RolloutContractEnforcementMode::Enforce));
    assert_eq!(eval.check.failure_reasons, vec!["missing_rollout_contract_check"]);
}

#[tokio::test]
async fn timeout_record_holds_under_enforce() {
    let ctx = TestCtx::new().await;
    let check = upsert_timeout_contract_check(&ctx.pool, &ctx.run, None, RolloutContractEnforcementMode::Enforce).await.unwrap();
    let eval = evaluate_terminal_check(check);
    assert_eval(&eval, RolloutContractPreflightAction::Hold, true, RolloutContractStatus::Timeout, RolloutContractDecision::Hold);
    assert_eq!(eval.check.failure_reasons, vec!["rollout_contract_preflight_timeout"]);
    assert_eq!(eval.check.preflight_timeout_seconds, PREFLIGHT_TIMEOUT_SECONDS);
    assert_has_diag(&eval.check, "metric:rollout_contract_run_start_block_total{proposal_id=\"unknown\",reason=\"rollout_contract_preflight_timeout\",enforcement_mode=\"enforce\"}=1");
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
        Path::new(&run.workspace_root).join(run.chainworks_meta_root.as_deref().unwrap()).join("readiness/rollout-contract-check.json"),
    );
}

#[test]
fn rollout_contract_projection_path_preserves_legacy_artifact_root_fallback() {
    let run = test_run();
    assert_eq!(
        rollout_contract_check_projection_path(&run),
        Path::new(&run.artifact_root).join("readiness/rollout-contract-check.json"),
    );
}

#[tokio::test]
async fn retry_exhausted_record_holds_under_enforce_and_counts_attempts() {
    let ctx = TestCtx::new().await;
    let err = anyhow::anyhow!("upsert rollout_contract_checks: database is locked");
    let attempts = PREFLIGHT_INFRA_RETRY_BACKOFF_MS.len() as i64;
    let check = upsert_retry_exhausted_contract_check(&ctx.pool, &ctx.run, None, RolloutContractEnforcementMode::Enforce, attempts, &err).await.unwrap();
    let eval = evaluate_terminal_check(check);
    assert_eval(&eval, RolloutContractPreflightAction::Hold, true, RolloutContractStatus::Fail, RolloutContractDecision::Hold);
    assert_eq!(eval.check.failure_reasons, vec!["rollout_contract_preflight_retry_exhausted"]);
    assert_eq!(eval.check.retry_count, attempts);
    assert_has_diag(&eval.check, "metric:rollout_contract_retry_exhausted_total{proposal_id=\"unknown\",failure_class=\"infrastructure\"}=1");
}

#[tokio::test]
async fn scheduling_time_waiver_allows_missing_contract_under_enforce() {
    let mut ctx = TestCtx::enforced().await;
    let waiver = ctx.set_waiver_policy(Utc::now() + chrono::Duration::hours(1));
    insert_test_command_journal(&ctx.pool, waiver["audit_event_id"].as_str().unwrap(), "StartRun", waiver["principal_id"].as_str().unwrap(), "operator").await;
    let eval = ctx.preflight(None).await;
    assert_eval(&eval, RolloutContractPreflightAction::Allow, false, RolloutContractStatus::Waived, RolloutContractDecision::Waive);
    assert_eq!(eval.check.enforcement_mode, RolloutContractEnforcementMode::Enforce);
    assert!(eval.check.waiver.is_some());
    let proj = ctx.read_projection();
    assert_eq!((&proj["status"], &proj["decision"]), (&serde_json::json!("waived"), &serde_json::json!("waive")));
    assert!(proj["waiver"].is_object());
    assert_has_diag(&eval.check, "metric:rollout_contract_waiver_total{proposal_id=\"unknown\",reason=\"scheduling_time_waiver\",waiver_state=\"active\"}=1");
}

#[tokio::test]
async fn expired_scheduling_time_waiver_holds_under_enforce() {
    let mut ctx = TestCtx::enforced().await;
    ctx.set_waiver_policy(Utc::now() - chrono::Duration::hours(1));
    let eval = ctx.preflight(None).await;
    assert_eval(&eval, RolloutContractPreflightAction::Hold, true, RolloutContractStatus::Fail, RolloutContractDecision::Hold);
    assert!(eval.check.failure_reasons.iter().any(|r| r.starts_with("expired_waiver:")));
}

#[tokio::test]
async fn cancellation_requested_holds_before_contract_linting() {
    let mut ctx = TestCtx::new().await;
    ctx.run.cancellation_requested_at = Some(Utc::now());
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eval(&eval, RolloutContractPreflightAction::Hold, true, RolloutContractStatus::Cancelled, RolloutContractDecision::Hold);
    assert_eq!(eval.check.failure_reasons, vec!["rollout_contract_preflight_cancelled"]);
    assert_has_diag(&eval.check, "metric:rollout_contract_preflight_cancelled_total{proposal_id=\"proposal-084\",reason=\"rollout_contract_preflight_cancelled\"}=1");
    let proj = ctx.read_projection();
    assert_eq!((&proj["status"], &proj["decision"]), (&serde_json::json!("cancelled"), &serde_json::json!("hold")));
}

#[tokio::test]
async fn p084_self_contract_normalizes_to_run_start_rollout_contract() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": P084_PROPOSAL,
        "proposal_revision_id": "p084-r5",
        "metrics": {
            "adoption_metric": { "name": "new_applicable_proposals_with_passing_rollout_contract_percent" },
            "operational_metrics": [
                "rollout_contract_lint_total{proposal_id,status,failure_reason}",
                "rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}",
            ],
        },
        "acceptance_criteria": [{ "id": "ac-006", "negative_fixture": "control-plane/contracts/rollout/negative/p084-self-contract-missing-readback-field.json" }],
        "p084_self_contract": {
            "applicability": "required",
            "gate_aliases": ["proposal-084", "p084"],
            "readback_fixture": READBACK_FIXTURE,
            "readback_lanes": ["run_report", "release_receipt", "mcp", "graphql"],
            "required_report_fields": REQUIRED_OPERATOR_READBACK_FIELDS,
            "rollback_disposition": {
                "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                "data_loss_risk": "none",
                "steps": ["Move enforcement mode through an audited mutation."],
            },
        },
    }));
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!((evaluate_terminal_check(check.clone()).action, &check.status, &check.decision), (RolloutContractPreflightAction::Allow, &RolloutContractStatus::Pass, &RolloutContractDecision::Release));
    assert_eq!(check.rollback_disposition["mode"], "feature_flag_disable_or_enforcement_mode_permissive");
    assert_eq!(check.rollback_disposition["steps"], serde_json::json!(["Move enforcement mode through an audited mutation."]));
    assert!(check.diagnostics.iter().any(|d| d.contains("rollout_contract_v1 passed") && d.contains("#p084_self_contract")));
    assert_has_diag(&check, "declared_operational_metric:rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}");
}

#[tokio::test]
async fn inline_contract_creates_pass_record_before_enqueue() {
    let ctx = TestCtx::new().await;
    let mut contract = valid_rollout_contract();
    contract["cutover_policy"] = cutover_policy();
    contract["metrics"]["operational_metrics"] = serde_json::json!([
        "rollout_contract_lint_total{proposal_id,status,failure_reason}",
        "rollout_contract_enforcement_mode_total{proposal_id,mode}",
        "rollout_contract_run_start_block_total{proposal_id,reason,enforcement_mode}",
        "rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}",
    ]);
    let artifact = ctx.write_p084_contract(contract);
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!((evaluate_terminal_check(check.clone()).action, &check.status, &check.decision), (RolloutContractPreflightAction::Allow, &RolloutContractStatus::Pass, &RolloutContractDecision::Release));
    assert_eq!((check.proposal_id.as_str(), check.proposal_revision_id.as_str()), ("proposal-084", "p084-r5"));
    assert!(check.failure_reasons.is_empty());
    assert_eq!((&check.projection_integrity, check.cutover_policy_revision.as_deref()), (&ProjectionIntegrity::Valid, Some("p084-cutover-v1")));
    assert!(check.diagnostics.iter().any(|d| d.contains("metric:rollout_contract_lint_total{proposal_id=\"proposal-084\",status=\"pass\",failure_reason=\"none\"}=1")));
    assert!(check.diagnostics.iter().any(|d| d.contains("metric:rollout_contract_enforcement_mode_total{proposal_id=\"proposal-084\",mode=\"enforce\"}=1")));
    assert_has_diag(&check, "declared_operational_metric:rollout_contract_permissive_dogfood_total{proposal_id,status,would_block}");
}

#[tokio::test]
async fn legacy_inline_rollout_contract_alias_creates_pass_record() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/089-temp-artifact-inventory.md",
        "proposal_revision_id": "p089-r2",
        "inline_rollout_contract_v1": valid_rollout_contract(),
    }));
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!((&check.status, &check.decision), (&RolloutContractStatus::Pass, &RolloutContractDecision::Release));
    assert!(check.diagnostics.iter().any(|d| d.contains("#inline_rollout_contract_v1")));
}

#[tokio::test]
async fn nested_rollout_contract_v1_under_rollout_creates_pass_record() {
    let ctx = TestCtx::new().await;
    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": "docs/proposals/089-temp-artifact-inventory.md",
        "proposal_revision_id": "p089-r13",
        "rollout": { "rollout_contract_v1": valid_rollout_contract() },
    }));
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!((&check.status, &check.decision), (&RolloutContractStatus::Pass, &RolloutContractDecision::Release));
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
        "inline_rollout_contract_v1": legacy,
    }));
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    assert_eq!((&check.status, &check.decision), (&RolloutContractStatus::Fail, &RolloutContractDecision::Hold));
    assert!(check.failure_reasons.iter().any(|r| r.starts_with("duplicate_source:")));
}

#[tokio::test]
async fn cutover_policy_grandfathers_pre_cutover_runs_as_not_applicable() {
    let mut ctx = TestCtx::new().await;
    ctx.run.started_at = DateTime::parse_from_rfc3339("2026-05-01T23:59:00Z").unwrap().with_timezone(&Utc);
    let mut contract = valid_rollout_contract();
    contract["cutover_policy"] = cutover_policy();
    let artifact = ctx.write_p084_contract(contract);
    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eval(&eval, RolloutContractPreflightAction::Allow, false, RolloutContractStatus::NotApplicable, RolloutContractDecision::NotApplicable);
    assert_eq!(eval.check.enforcement_mode, RolloutContractEnforcementMode::Enforce);
    assert_has_diag(&eval.check, "rollout_contract_cutover_grandfathered_until=2026-05-02T00:00:00+00:00");
}

#[tokio::test]
async fn invalid_inline_contract_creates_hold_record_under_enforce() {
    let ctx = TestCtx::new().await;
    let mut contract = valid_rollout_contract();
    contract["commands"]["allowlist"] = serde_json::json!(["./scripts/test-gate.sh proposal-084 && rm"]);
    let artifact = ctx.write_p084_contract(contract);
    let check = ctx.lint_upsert(&artifact, RolloutContractEnforcementMode::Enforce).await;
    let eval = evaluate_terminal_check(check.clone());
    assert_eval(&eval, RolloutContractPreflightAction::Hold, true, RolloutContractStatus::Fail, RolloutContractDecision::Hold);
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
            "missing_schema_proof": "Every referenced schema symbol needs proof.",
        });
    });
    assert!(lint.failures.is_empty(), "hold_conditions_detail map should be valid: {:?}", lint.failures);
}

#[test]
fn lint_rejects_missing_readback_fixture_path() {
    let lint = lint_with_fixtures(|c| {
        c["readback_fixture"] = serde_json::json!("control-plane/contracts/rollout/operator-readback/missing.json");
    });
    assert!(lint.failures.iter().any(|f| f.starts_with("missing_fixture_path: readback_fixture")));
}

#[test]
fn lint_rejects_missing_negative_fixture_path() {
    let lint = lint_with_fixtures(|c| {
        c["negative_fixtures"]["missing"] = serde_json::json!("control-plane/contracts/rollout/negative/missing.json");
    });
    assert!(lint.failures.iter().any(|f| f.starts_with("missing_fixture_path: negative_fixtures.missing")));
}

#[test]
fn materialize_missing_rollout_fixture_placeholders_unblocks_declared_paths() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("control-plane/contracts/rollout")).unwrap();
    let mut contract = valid_rollout_contract();
    let rb = "control-plane/contracts/rollout/operator-readback/p085-test-full-surface.fixture.json";
    let neg = "control-plane/contracts/rollout/negative/p085-test-missing-affordance-row.json";
    contract["readback_fixture"] = serde_json::json!(rb);
    contract["negative_fixtures"] = serde_json::json!({ "missing_affordance_row": neg });
    let data = serde_json::to_vec(&serde_json::json!({
        "title": "P085 fixture materialization test",
        "proposal_revision_id": "p085-test-r1",
        "rollout_contract_v1": contract,
    })).unwrap();
    let (proposal_path, root) = (dir.path().join("proposal.json"), dir.path().to_string_lossy());
    let before = approved_proposal_rollout_contract_lint_failures(&data, &proposal_path, &root).unwrap();
    assert!(before.iter().any(|f| f.starts_with("missing_fixture_path: readback_fixture")));
    assert!(before.iter().any(|f| f.starts_with("missing_fixture_path: negative_fixtures.missing_affordance_row")));
    assert_eq!(materialize_missing_rollout_contract_fixture_placeholders(&data, &proposal_path, &root).unwrap().len(), 2);
    assert!(dir.path().join(rb).exists() && dir.path().join(neg).exists());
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
    assert_eq!((&eval.action, &eval.check.status), (&RolloutContractPreflightAction::Hold, &RolloutContractStatus::Fail));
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
    assert_eq!((&proj["status"], &proj["decision"], &proj["projection_integrity"]), (&serde_json::json!("pass"), &serde_json::json!("release"), &serde_json::json!("valid")));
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
    assert_eq!((&eval.action, eval.would_block, &eval.check.status), (&RolloutContractPreflightAction::Allow, false, &RolloutContractStatus::Pass));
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
    assert_eq!((&first.action, &second.action, first.check.id), (&RolloutContractPreflightAction::Allow, &RolloutContractPreflightAction::Allow, second.check.id));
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
    assert_eq!((&eval.action, eval.check.id, &eval.check.status, &eval.check.projection_integrity), (&RolloutContractPreflightAction::Allow, stored.id, &RolloutContractStatus::Pass, &ProjectionIntegrity::Valid));
    let proj = ctx.read_projection();
    assert_eq!((&proj["authoritative_record_id"], &proj["status"], &proj["projection_integrity"]), (&serde_json::json!(stored.id.to_string()), &serde_json::json!("pass"), &serde_json::json!("valid")));
}

#[tokio::test]
async fn terminal_check_is_not_reused_after_approved_proposal_hash_drift() {
    let ctx = TestCtx::enforced().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let first = ctx.preflight(Some(&artifact)).await;
    assert_eq!(first.action, RolloutContractPreflightAction::Allow);
    let mut changed = valid_rollout_contract();
    changed["commands"]["allowlist"] = serde_json::json!(["./scripts/test-gate.sh proposal-084 && rm"]);
    ctx.write_proposal(&p084_proposal("p084-r6", changed));
    let second = ctx.preflight(Some(&artifact)).await;
    assert_ne!(first.check.id, second.check.id);
    assert_eq!((&second.action, second.would_block, &second.check.status), (&RolloutContractPreflightAction::Hold, true, &RolloutContractStatus::Stale));
    assert_eq!(second.check.failure_reasons, vec!["stale_rollout_contract_check_hash_drift"]);
    assert!(second.check.diagnostics.iter().any(|d| d.contains("proposal_content_hash")));
}

#[tokio::test]
async fn missing_contract_check_recomputes_after_approved_proposal_repair() {
    let ctx = TestCtx::enforced().await;
    let missing = ctx.preflight(None).await;
    assert_eq!((&missing.action, &missing.check.status), (&RolloutContractPreflightAction::Hold, &RolloutContractStatus::MissingContract));
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let repaired = ctx.preflight(Some(&artifact)).await;
    assert_ne!(missing.check.id, repaired.check.id);
    assert_eq!((&repaired.action, &repaired.check.status, &repaired.check.decision, &repaired.check.projection_integrity), (&RolloutContractPreflightAction::Allow, &RolloutContractStatus::Pass, &RolloutContractDecision::Release, &ProjectionIntegrity::Valid));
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
    assert_eq!((&repaired.action, &repaired.check.status, &repaired.check.decision, &repaired.check.projection_integrity), (&RolloutContractPreflightAction::Allow, &RolloutContractStatus::Pass, &RolloutContractDecision::Release, &ProjectionIntegrity::Valid));
}

#[tokio::test]
async fn stale_hash_drift_with_prior_green_recomputes_on_next_preflight() {
    let ctx = TestCtx::enforced().await;
    let artifact = ctx.write_p084_contract(valid_rollout_contract());
    let first = ctx.preflight(Some(&artifact)).await;
    assert_eq!((&first.action, &first.check.status), (&RolloutContractPreflightAction::Allow, &RolloutContractStatus::Pass));
    ctx.write_proposal(&p084_proposal("p084-r6", valid_rollout_contract()));
    let stale = ctx.preflight(Some(&artifact)).await;
    assert_eq!((&stale.action, &stale.check.status), (&RolloutContractPreflightAction::Hold, &RolloutContractStatus::Stale));
    assert_eq!(stale.check.failure_reasons, vec!["stale_rollout_contract_check_hash_drift"]);
    let reindexed = ctx.preflight(Some(&artifact)).await;
    assert_ne!(stale.check.id, reindexed.check.id);
    assert_eq!((&reindexed.action, &reindexed.check.status, &reindexed.check.decision, &reindexed.check.projection_integrity), (&RolloutContractPreflightAction::Allow, &RolloutContractStatus::Pass, &RolloutContractDecision::Release, &ProjectionIntegrity::Valid));
    assert_eq!(reindexed.check.proposal_revision_id, "p084-r6");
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
    assert_eq!((&check.status, check.redaction_state.as_str()), (&RolloutContractStatus::Fail, "partial"));
    assert_eq!(check.failure_reasons, vec!["unsafe_approved_proposal_artifact_path"]);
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
    let fixture_dir = ctx.dir.path().join("control-plane/contracts/rollout");
    std::fs::create_dir_all(&fixture_dir).unwrap();
    let outside = ctx.dir.path().join("outside-sidecar.json");
    std::fs::write(&outside, serde_json::to_vec(&valid_rollout_contract()).unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, fixture_dir.join("sidecar.json")).unwrap();
    let artifact = ctx.write_proposal(&serde_json::json!({
        "source_proposal": P084_PROPOSAL,
        "proposal_revision_id": "p084-r5",
        "rollout_contract_sidecar": "control-plane/contracts/rollout/sidecar.json",
    }));
    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!((&eval.action, &eval.check.status), (&RolloutContractPreflightAction::Hold, &RolloutContractStatus::Fail));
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
    assert_eq!((&eval.action, eval.would_block, &eval.check.status, &eval.check.projection_integrity), (&RolloutContractPreflightAction::Hold, true, &RolloutContractStatus::TamperDetected, &ProjectionIntegrity::TamperDetected));
    assert_eq!(eval.check.failure_reasons, vec!["tamper_detected_rollout_contract_projection"]);
    assert_has_diag(&eval.check, "metric:rollout_contract_tamper_or_stale_projection_total{proposal_id=\"proposal-084\",projection_integrity=\"tamper_suspect\"}=1");
    let rewritten = ctx.read_projection();
    assert_eq!((&rewritten["status"], &rewritten["projection_integrity"]), (&serde_json::json!("tamper_detected"), &serde_json::json!("tamper_detected")));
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
    rollout_contract_checks::upsert_rollout_contract_check(&ctx.pool, &replacement, first.updated_at + chrono::Duration::seconds(1)).await.unwrap();
    let eval = ctx.preflight(Some(&artifact)).await;
    assert_eq!((&eval.action, eval.would_block, &eval.check.status, &eval.check.projection_integrity), (&RolloutContractPreflightAction::Allow, true, &RolloutContractStatus::Stale, &ProjectionIntegrity::Stale));
    assert_eq!(eval.check.failure_reasons, vec!["stale_rollout_contract_projection"]);
    assert_has_diag(&eval.check, "metric:rollout_contract_tamper_or_stale_projection_total{proposal_id=\"proposal-084\",projection_integrity=\"stale\"}=1");
}

#[tokio::test]
async fn p117_readback_uses_saved_transport_and_one_accepted_generation() {
    let (_dir, pool, _) = registered_run_dir().await;
    for mode in ["versioned_api", "files"] {
        let mut run = test_run();
        run.workflow_snapshot_json = Some(serde_json::json!({"workflow":{"execution":{"artifact_transport":mode}}}).to_string());
        insert_idea(&pool, run.idea_id, "P117 readback", "fixture").await;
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
        for lane in LANES {
            let got = rollout_contract_readback_for_lane(&pool, run.id, &check, lane).await.unwrap();
            let (transport, input, accepted, behavior, cutover, missing) = if lane == "graphql" {
                ("artifactTransport", "inputGeneration", "acceptedGeneration", "p117BehavioralGateStatus", "p117FullCutoverStatus", "p117MissingProofs")
            } else {
                ("artifact_transport", "input_generation", "accepted_generation", "p117_behavioral_gate_status", "p117_full_cutover_status", "p117_missing_proofs")
            };
            assert_eq!(got[transport], mode, "{lane}: transport must come from the saved run");
            assert_eq!((&got[input], &got[accepted], &got[behavior], &got[cutover]), (&serde_json::json!(1), &serde_json::json!(2), &serde_json::json!("not_run"), &serde_json::json!("hold")));
            assert!(got[missing].as_array().unwrap().iter().any(|v| v == "E1"));
        }
    }
    pool.close().await;
}

#[tokio::test]
async fn review_context_approved_sidecar_passes_real_enforce_preflight() {
    let (dir, pool, run) = registered_run_dir().await;
    copy_evidence_fixtures(dir.path(), "review-context");
    assert!(!dir.path().join("docs/proposals").exists());
    let proposal_path = dir.path().join("approved.json");
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().into_owned());
    let enforce = test_effective_policy(RolloutContractEnforcementMode::Enforce);
    for sidecar in [
        "control-plane/contracts/rollout/review-context/rollout-contract.json",
        // A frozen payload remains valid after its proposal is retired.
        "docs/proposals/113/rollout-contract.json",
    ] {
        std::fs::write(&proposal_path, serde_json::to_vec(&serde_json::json!({
            "proposal_id": "review-context",
            "proposal_revision_id": "review-context-enforce-fixture",
            "rollout_contract_sidecar": sidecar,
        })).unwrap()).unwrap();
        let check = upsert_linted_contract_check(&pool, &run, &artifact, &enforce, 0).await.unwrap().unwrap();
        assert_eq!(check.status, RolloutContractStatus::Pass, "{sidecar}: {:?}", check.failure_reasons);
        assert_eq!(
        (&check.decision, evaluate_terminal_check(check.clone()).action),
        (&RolloutContractDecision::Release, RolloutContractPreflightAction::Allow),
    );
    }
    std::fs::remove_file(dir.path().join("control-plane/contracts/rollout/review-context/failure-cases.fixture.json")).unwrap();
    let check = upsert_linted_contract_check(&pool, &run, &artifact, &enforce, 0).await.unwrap().unwrap();
    assert_eq!(
        (&check.status, &check.decision, evaluate_terminal_check(check.clone()).action),
        (&RolloutContractStatus::Fail, &RolloutContractDecision::Hold, RolloutContractPreflightAction::Hold),
    );
}

#[test]
fn review_context_retired_sidecar_alias_is_exact_and_preserves_safety() {
    let dir = TempDir::new().unwrap();
    let canonical = dir.path().join("control-plane/contracts/rollout/review-context/rollout-contract.json");
    std::fs::create_dir_all(canonical.parent().unwrap()).unwrap();
    let expected = valid_rollout_contract();
    std::fs::write(&canonical, serde_json::to_vec(&expected).unwrap()).unwrap();
    let (proposal_path, workspace) = (dir.path().join("approved.json"), dir.path().to_str().unwrap());
    let load = |sidecar: &str| extract_rollout_contract_source(&serde_json::json!({"rollout_contract_sidecar": sidecar}), &proposal_path, workspace).unwrap().unwrap();
    let legacy = "docs/proposals/113/rollout-contract.json";
    let loaded = load(legacy);
    assert!(loaded.extraction_failures.is_empty());
    assert_eq!((loaded.contract, loaded.source.as_str()), (expected.clone(), legacy));
    for lookalike in ["docs/proposals/113/other.json", "docs/proposals/113/rollout-contract.json.bak", "docs/proposals/113/../113/rollout-contract.json"] {
        assert!(!load(lookalike).extraction_failures.is_empty(), "{lookalike}");
    }
    let legacy_path = dir.path().join(legacy);
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    let mut legacy_contract = expected.clone();
    legacy_contract["operator_message"] = serde_json::json!("Workspace-specific legacy contract");
    std::fs::write(&legacy_path, serde_json::to_vec(&legacy_contract).unwrap()).unwrap();
    assert_eq!(load(legacy).contract, legacy_contract);
    std::fs::remove_file(&canonical).unwrap();
    let loaded = load(legacy);
    assert!(loaded.extraction_failures.is_empty() && loaded.contract == legacy_contract);
    std::fs::write(&canonical, serde_json::to_vec(&expected).unwrap()).unwrap();
    std::fs::write(&legacy_path, b"invalid legacy JSON").unwrap();
    assert!(!load(legacy).extraction_failures.is_empty());
    std::fs::remove_file(&legacy_path).unwrap();
    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("rollout-contract.json");
        std::fs::write(&target, serde_json::to_vec(&legacy_contract).unwrap()).unwrap();
        for link_target in [target, outside.path().join("missing.json")] {
            std::os::unix::fs::symlink(link_target, &legacy_path).unwrap();
            assert!(!load(legacy).extraction_failures.is_empty());
            std::fs::remove_file(&legacy_path).unwrap();
        }
        let parent = legacy_path.parent().unwrap();
        std::fs::remove_dir(parent).unwrap();
        for dir_target in [outside.path().to_path_buf(), outside.path().join("missing-directory")] {
            std::os::unix::fs::symlink(dir_target, parent).unwrap();
            assert!(!load(legacy).extraction_failures.is_empty());
            std::fs::remove_file(parent).unwrap();
        }
        std::fs::write(parent, b"not a directory").unwrap();
        assert!(!load(legacy).extraction_failures.is_empty());
        std::fs::remove_file(parent).unwrap();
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

async fn assert_p115_lanes(pool: &PgPool, run_id: RunId, check: &StoredRolloutContractCheck, status: &str, decision: &str, full: bool) {
    for lane in LANES {
        let rb = rollout_contract_readback_for_lane(pool, run_id, check, lane).await.unwrap();
        let gql = lane == "graphql";
        assert_eq!(rb["status"], status);
        assert_eq!(rb[if gql { "backendDecision" } else { "backend_decision" }], decision);
        if status != "fail" {
            assert_eq!(rb[if gql { "sourceLane" } else { "source_lane" }], lane);
        }
        if status != "missing_contract" {
            assert_eq!(rb[if gql { "newPostgresqlAdmissionEnabled" } else { "new_postgresql_admission_enabled" }], false);
            assert_eq!(rb[if gql { "historySearchAdmissionEnabled" } else { "history_search_admission_enabled" }], false);
        }
        if full {
            let pairs: &[(&str, &str, serde_json::Value)] = &[
                ("storageBackend", "storage_backend", serde_json::json!("postgresql_v1")),
                ("routeEpoch", "route_epoch", serde_json::json!(1)),
                ("routeAdmissionState", "route_admission_state", serde_json::json!("open")),
                ("nativeBehavioralGateStatus", "native_behavioral_gate_status", serde_json::json!("not_run")),
                ("placementTrialStatus", "placement_trial_status", serde_json::json!("not_run")),
            ];
            for (camel, snake, expected) in pairs {
                assert_eq!(rb[if gql { *camel } else { *snake }], *expected);
            }
            for field in REVIEW_STORAGE_READBACK_FIELDS {
                let key = if gql { review_storage_readback_camel_key(field) } else { *field };
                assert!(rb.as_object().unwrap().contains_key(key), "{lane} lane missing {key}");
            }
        }
    }
}

#[tokio::test]
async fn review_storage_approved_sidecar_enforce_preflight_and_four_lane_parity() {
    let (dir, pool, run) = registered_run_dir().await;
    crate::pg_fixture::require_postgres(&pool).await.unwrap();
    insert_idea(&pool, run.idea_id, "P115", "review-storage").await;
    db::repos::runs::insert(&pool, &run).await.unwrap();
    copy_evidence_fixtures(dir.path(), "review-storage");
    let enforce = test_effective_policy(RolloutContractEnforcementMode::Enforce);

    // 1. Missing contract holds under enforce with 4-lane parity.
    let missing_eval = implementation_run_start_rollout_contract_preflight(&pool, &run, None).await.unwrap();
    assert_eq!((&missing_eval.action, &missing_eval.check.status, &missing_eval.check.decision), (&RolloutContractPreflightAction::Hold, &RolloutContractStatus::MissingContract, &RolloutContractDecision::Hold));
    assert_p115_lanes(&pool, run.id, &missing_eval.check, "missing_contract", "hold", false).await;

    // 2. Valid review-storage sidecar passes enforce preflight with admissions closed and 15 P115 fields in all 4 lanes.
    let sidecar = "control-plane/contracts/rollout/review-storage/rollout-contract.json";
    let proposal_path = dir.path().join("approved.json");
    std::fs::write(&proposal_path, serde_json::to_vec(&serde_json::json!({
        "proposal_id": "review-storage",
        "proposal_revision_id": "review-storage-enforce-fixture",
        "rollout_contract_sidecar": sidecar,
    })).unwrap()).unwrap();
    let artifact = test_artifact(&run, proposal_path.to_string_lossy().into_owned());
    let pass_eval = implementation_run_start_rollout_contract_preflight(&pool, &run, Some(&artifact)).await.unwrap();
    assert_eq!(pass_eval.action, RolloutContractPreflightAction::Allow, "{:?}", pass_eval.check.failure_reasons);
    assert_eq!((&pass_eval.check.status, &pass_eval.check.decision), (&RolloutContractStatus::Pass, &RolloutContractDecision::Release));
    assert_eq!(pass_eval.check.cutover_policy_revision.as_deref(), Some("review-storage-postgresql-only-v6"));

    let mut by_revision = pass_eval.check.clone();
    by_revision.proposal_id = "custom-approved-proposal".into();
    assert!(is_review_storage_rollout_contract(&by_revision));
    for rev in ["review-storage-postgresql-only-v3", "review-storage-postgresql-only-v2", "review-storage-placement-v1"] {
        by_revision.cutover_policy_revision = Some(rev.into());
        assert!(is_review_storage_rollout_contract(&by_revision));
    }
    by_revision.cutover_policy_revision = None;
    assert!(!is_review_storage_rollout_contract(&by_revision));
    assert_p115_lanes(&pool, run.id, &pass_eval.check, "pass", "release", true).await;

    let declaration = dir.path().join(sidecar);
    let approved = std::fs::read_to_string(&declaration).unwrap();
    for changed in [
        approved.replace("review-storage-postgresql-only-v6", "review-storage-postgresql-only-v5"),
        approved.replace("review-storage-postgresql-only-v6", "review-storage-postgresql-only-v4"),
        format!("{approved} "),
    ] {
        std::fs::write(&declaration, changed).unwrap();
        let check = upsert_linted_contract_check(&pool, &run, &artifact, &enforce, 0).await.unwrap().unwrap();
        assert!(check.failure_reasons.iter().any(|r| r.contains("review_storage_declaration_mismatch")));
        assert_eq!(evaluate_terminal_check(check).action, RolloutContractPreflightAction::Hold);
    }
    std::fs::write(&declaration, &approved).unwrap();

    // 3. Invalid negative fixture holds under enforce with 4-lane parity.
    let neg_path = dir.path().join("control-plane/contracts/rollout/review-storage/failure-cases.fixture.json");
    std::fs::write(&neg_path, b"{not valid json").unwrap();
    let invalid = upsert_linted_contract_check(&pool, &run, &artifact, &enforce, 0).await.unwrap().unwrap();
    assert_eq!((&invalid.status, &invalid.decision), (&RolloutContractStatus::Fail, &RolloutContractDecision::Hold));
    assert!(invalid.failure_reasons.iter().any(|r| r.contains("invalid_fixture_json")));
    assert_eq!(evaluate_terminal_check(invalid.clone()).action, RolloutContractPreflightAction::Hold);
    assert_p115_lanes(&pool, run.id, &invalid, "fail", "hold", false).await;

    // 4. Missing negative fixture holds under enforce.
    std::fs::remove_file(&neg_path).unwrap();
    let missing_neg = upsert_linted_contract_check(&pool, &run, &artifact, &enforce, 0).await.unwrap().unwrap();
    assert_eq!((&missing_neg.status, &missing_neg.decision), (&RolloutContractStatus::Fail, &RolloutContractDecision::Hold));
    assert!(missing_neg.failure_reasons.iter().any(|r| r.contains("missing_fixture_path")));
    assert_eq!(evaluate_terminal_check(missing_neg).action, RolloutContractPreflightAction::Hold);
}
