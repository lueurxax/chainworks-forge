use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use db::repos::rollout_contract_checks::{
    self, ProjectionIntegrity, RolloutContractDecision, RolloutContractEnforcementMode,
    RolloutContractLifecycleState, RolloutContractStatus, StoredRolloutContractCheck,
    UpsertRolloutContractCheck,
};
use domain::{artifact::Artifact, run::Run};
use sha2::Digest;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::{sleep, timeout, Duration};
use tracing::warn;
use uuid::Uuid;

const CHECKER_VERSION: &str = "p084-engine-preflight-v1";
const PREFLIGHT_TIMEOUT_SECONDS: i64 = 45;
const PREFLIGHT_INFRA_RETRY_BACKOFF_MS: &[u64] = &[25, 75, 150];
const MAX_ROLLOUT_CONTRACT_INPUT_BYTES: u64 = 1024 * 1024;
const DEFAULT_PROPOSAL_ID: &str = "unknown";
const DEFAULT_PROPOSAL_REVISION_ID: &str = "unknown";
const DEFAULT_PROPOSAL_CONTENT_HASH: &str = "sha256:unknown";
const DEFAULT_CONTRACT_OBJECT_HASH: &str = "sha256:unknown";
const DEFAULT_CONTENT_SNAPSHOT_ID: &str = "unknown";
const ROLLOUT_CONTRACT_SCHEMA_VERSION: &str = "rollout_contract_v1";
const ROLLOUT_PREFLIGHT_POLICY_KEY: &str = "rollout_contract_preflight";
const FIXTURE_ROOT: &[&str] = &["docs/evidence/rollout-contract"];
const SIDECAR_ROOTS: &[&str] = &["docs/proposals", "docs/evidence/rollout-contract"];

const REQUIRED_WHEN_APPLICABLE: &[&str] = &[
    "gate_aliases", "commands", "migrations", "metrics", "readback_lanes",
    "readback_fields", "readback_fixture", "operator_report_fields",
    "hold_conditions", "rollback_disposition", "decision_vocabulary", "negative_fixtures",
];
const ALLOWED_TOP_LEVEL_FIELDS: &[&str] = &[
    "schema_version", "applicability", "gate_aliases", "commands", "migrations", "metrics",
    "readback_lanes", "readback_fields", "readback_fixture", "operator_report_fields",
    "hold_conditions", "hold_conditions_detail", "rollback_disposition", "decision_vocabulary",
    "negative_fixtures", "not_applicable_justification", "not_applicable_justifications",
    "cutover_policy", "operator_message",
];
const ALLOWED_COMMAND_FIELDS: &[&str] = &["allowlist", "commentary"];
const ALLOWED_MIGRATION_FIELDS: &[&str] = &["not_applicable", "justification", "description"];
const ALLOWED_METRIC_FIELDS: &[&str] = &["adoption_metric", "operational_metrics"];
const ALLOWED_ROLLBACK_FIELDS: &[&str] = &["mode", "data_loss_risk", "steps"];
const ALLOWED_CUTOVER_FIELDS: &[&str] = &[
    "revision", "enforcement_mode_at_cutover", "applicable_to",
    "grandfathered_rendering", "effective_timestamp_iso8601",
];
const ALLOWED_READBACK_LANES: &[&str] = &["run_report", "mcp", "release_receipt", "graphql"];
const ALLOWED_DATA_LOSS_RISK: &[&str] = &["none", "low", "medium", "high"];
const ALLOWED_ENFORCEMENT_MODES: &[&str] = &["enforce", "permissive", "disabled"];
const ALLOWED_DECISION_VOCABULARY: &[&str] = &[
    "pass", "fail", "waived", "not_applicable", "timeout", "cancelled",
    "missing_contract", "tamper_detected", "stale", "release", "hold", "waive",
];
const REQUIRED_OPERATOR_READBACK_FIELDS: &[&str] = &[
    "rollout_contract_status", "rollout_contract_decision", "rollout_contract_failure_reasons",
    "rollout_contract_waiver_state", "rollout_contract_waiver_expires_at",
    "rollout_contract_enforcement_mode", "rollout_contract_enforcement_mode_reason",
    "rollout_contract_hold_conditions", "rollout_contract_rollback_disposition",
    "rollout_contract_source_lane", "rollout_contract_enabled_state",
    "rollout_contract_disabled_reason_code", "rollout_contract_action_id",
    "rollout_contract_operator_message", "rollout_contract_projection_integrity",
    "rollout_contract_cutover_policy_revision", "rollout_contract_diagnostic_redaction",
    "rollout_contract_next_steps",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RolloutContractPreflightAction {
    Allow,
    Hold,
}

#[derive(Clone, Debug)]
pub struct RolloutContractPreflightEvaluation {
    pub action: RolloutContractPreflightAction,
    pub check: StoredRolloutContractCheck,
    pub would_block: bool,
}

pub async fn implementation_run_start_rollout_contract_preflight(
    pool: &SqlitePool,
    run: &Run,
    approved_proposal: Option<&Artifact>,
) -> Result<RolloutContractPreflightEvaluation> {
    let singleflight_key = preflight_singleflight_key(pool, run, approved_proposal).await?;
    let singleflight_lock = preflight_singleflight_lock(&singleflight_key);
    let guard = singleflight_lock.lock().await;

    let result = match timeout(
        Duration::from_secs(PREFLIGHT_TIMEOUT_SECONDS as u64),
        preflight_with_retries(pool, run, approved_proposal),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            let mode = terminal_failure_enforcement_mode(pool, run).await;
            let check = record_preflight_outcome(
                pool, run, approved_proposal, mode, 0, PreflightOutcome::Timeout,
            )
            .await?;
            write_rollout_contract_check_projection(run, &check)?;
            Ok(evaluate_terminal_check(check))
        }
    };

    cleanup_preflight_singleflight_lock(&singleflight_key, &singleflight_lock);
    drop(guard);
    result
}

async fn preflight_with_retries(
    pool: &SqlitePool,
    run: &Run,
    approved_proposal: Option<&Artifact>,
) -> Result<RolloutContractPreflightEvaluation> {
    let mut retry_count = 0_i64;
    loop {
        match preflight_inner(pool, run, approved_proposal, retry_count).await {
            Ok(eval) => return Ok(eval),
            Err(error) if should_retry_preflight_error(&error) => {
                let Some(backoff_ms) = PREFLIGHT_INFRA_RETRY_BACKOFF_MS.get(retry_count as usize) else {
                    let mode = terminal_failure_enforcement_mode(pool, run).await;
                    let check = record_preflight_outcome(
                        pool, run, approved_proposal, mode, retry_count,
                        PreflightOutcome::RetryExhausted(&error),
                    )
                    .await?;
                    write_rollout_contract_check_projection(run, &check)?;
                    return Ok(evaluate_terminal_check(check));
                };
                retry_count += 1;
                sleep(Duration::from_millis(*backoff_ms)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

async fn preflight_inner(
    pool: &SqlitePool,
    run: &Run,
    approved_proposal: Option<&Artifact>,
    retry_count: i64,
) -> Result<RolloutContractPreflightEvaluation> {
    if run.cancellation_requested_at.is_some() {
        let mode = default_rollout_contract_enforcement_mode();
        let check = record_preflight_outcome(
            pool, run, approved_proposal, mode, retry_count, PreflightOutcome::Cancelled,
        )
        .await?;
        write_rollout_contract_check_projection(run, &check)?;
        return Ok(evaluate_terminal_check(check));
    }

    let verified = verified_p039_approved_proposal(pool, run, approved_proposal).await?;
    let current_identity = match (&verified, approved_proposal) {
        (Some((path, data)), Some(artifact)) => contract_identity_from_data(run, artifact, path, data)?,
        _ => current_contract_identity(pool, run, approved_proposal).await?,
    };
    if let Some(check) =
        rollout_contract_checks::find_terminal_rollout_contract_check_for_run(pool, run.id.inner()).await?
    {
        if approved_proposal.is_some() && terminal_check_can_be_recomputed_after_repair(pool, run, &check).await? {
            return upsert_current_rollout_contract_check(pool, run, approved_proposal, retry_count).await;
        }
        let check = if let Some(drift) = current_identity.as_ref().and_then(|id| id.drift_from(&check)) {
            upsert_hash_drift_contract_check(pool, &check, &drift, retry_count).await?
        } else if let Some(integrity) = classify_existing_projection(run, &check)? {
            upsert_projection_integrity_check(pool, &check, integrity, retry_count).await?
        } else {
            check
        };
        write_rollout_contract_check_projection(run, &check)?;
        return Ok(evaluate_terminal_check(check));
    }
    upsert_current_rollout_contract_check(pool, run, approved_proposal, retry_count).await
}

async fn upsert_current_rollout_contract_check(
    pool: &SqlitePool,
    run: &Run,
    approved_proposal: Option<&Artifact>,
    retry_count: i64,
) -> Result<RolloutContractPreflightEvaluation> {
    let policy = effective_preflight_policy(pool, run, Utc::now()).await?;
    let mode = policy.enforcement_mode.clone();
    let outcome = if !policy.failures.is_empty() {
        PreflightOutcome::Invalid {
            failures: policy.failures.clone(),
            diagnostics: if policy.diagnostics.is_empty() {
                vec!["invalid rollout contract run-start preflight policy".into()]
            } else {
                policy.diagnostics.clone()
            },
        }
    } else if let Some(waiver) = policy.active_waiver.clone() {
        PreflightOutcome::Waived(waiver)
    } else if mode == RolloutContractEnforcementMode::Disabled {
        PreflightOutcome::Disabled(&policy)
    } else {
        if let Some(artifact) = approved_proposal {
            if let Some(check) =
                upsert_linted_contract_check(pool, run, artifact, &policy, retry_count).await?
            {
                write_rollout_contract_check_projection(run, &check)?;
                return Ok(evaluate_terminal_check(check));
            }
        }
        PreflightOutcome::Missing
    };
    let check = record_preflight_outcome(pool, run, approved_proposal, mode, retry_count, outcome).await?;
    write_rollout_contract_check_projection(run, &check)?;
    Ok(evaluate_terminal_check(check))
}

async fn terminal_check_can_be_recomputed_after_repair(
    pool: &SqlitePool,
    run: &Run,
    previous: &StoredRolloutContractCheck,
) -> Result<bool> {
    if matches!(
        previous.status,
        RolloutContractStatus::MissingContract | RolloutContractStatus::Fail | RolloutContractStatus::Timeout
    ) {
        return Ok(true);
    }
    if previous.status != RolloutContractStatus::Stale {
        return Ok(false);
    }
    if previous.failure_reasons.iter().any(|r| r == "stale_rollout_contract_check_hash_drift") {
        return Ok(true);
    }
    let green_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rollout_contract_checks WHERE run_id = ?1 AND lifecycle_state = 'terminal' AND ((status = 'pass' AND decision = 'release') OR (status = 'waived' AND decision = 'waive') OR (status = 'not_applicable' AND decision = 'not_applicable'))",
    )
    .bind(run.id.inner().to_string())
    .fetch_one(pool)
    .await
    .context("count green terminal rollout_contract_checks for drift recompute")?;
    Ok(green_count == 0)
}

#[derive(Clone, Debug)]
struct CurrentContractIdentity {
    proposal_id: String,
    proposal_revision_id: String,
    proposal_content_hash: String,
    contract_object_hash: String,
    content_snapshot_id: String,
}

#[derive(Clone, Debug)]
struct ContractIdentityDrift {
    identity: CurrentContractIdentity,
    mismatches: Vec<String>,
}

impl CurrentContractIdentity {
    fn drift_from(&self, check: &StoredRolloutContractCheck) -> Option<ContractIdentityDrift> {
        let mismatches: Vec<String> = [
            ("proposal_revision_id", &self.proposal_revision_id, &check.proposal_revision_id),
            ("proposal_content_hash", &self.proposal_content_hash, &check.proposal_content_hash),
            ("contract_object_hash", &self.contract_object_hash, &check.contract_object_hash),
            ("content_snapshot_id", &self.content_snapshot_id, &check.content_snapshot_id),
        ]
        .into_iter()
        .filter(|(_, a, b)| a != b)
        .map(|(name, _, _)| name.to_string())
        .collect();
        (!mismatches.is_empty()).then(|| ContractIdentityDrift { identity: self.clone(), mismatches })
    }
}

fn should_retry_preflight_error(error: &anyhow::Error) -> bool {
    let messages = error.chain().map(|c| c.to_string()).collect::<Vec<_>>().join(" | ");
    [
        "upsert rollout_contract_checks", "find terminal rollout_contract_check",
        "find rollout_contract_check", "rollout contract check not found after upsert",
        "write rollout contract check projection", "read rollout contract projection",
        "create projection directory", "create temp projection", "write temp projection",
        "finish temp projection", "fsync temp projection", "rename temp projection",
        "fsync projection directory",
    ]
    .iter()
    .any(|m| messages.contains(m))
}

static PREFLIGHT_SINGLEFLIGHT: OnceLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();

async fn preflight_singleflight_key(pool: &SqlitePool, run: &Run, approved_proposal: Option<&Artifact>) -> Result<String> {
    let revision_id = proposal_metadata_from_artifact(pool,run,approved_proposal).await?
        .map(|metadata| metadata.proposal_revision_id)
        .unwrap_or_else(|| DEFAULT_PROPOSAL_REVISION_ID.to_string());
    Ok(format!("{}:{revision_id}", run.id.inner()))
}

fn preflight_singleflight_lock(key: &str) -> Arc<AsyncMutex<()>> {
    let map = PREFLIGHT_SINGLEFLIGHT.get_or_init(|| Mutex::new(HashMap::new()));
    map.lock()
        .expect("rollout preflight singleflight map poisoned")
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}

fn cleanup_preflight_singleflight_lock(key: &str, lock: &Arc<AsyncMutex<()>>) {
    let Some(map) = PREFLIGHT_SINGLEFLIGHT.get() else { return };
    let mut locks = map.lock().expect("rollout preflight singleflight map poisoned");
    if locks.get(key).is_some_and(|s| Arc::ptr_eq(s, lock) && Arc::strong_count(s) <= 2) {
        locks.remove(key);
    }
}

fn default_rollout_contract_enforcement_mode() -> RolloutContractEnforcementMode {
    RolloutContractEnforcementMode::Enforce
}

async fn terminal_failure_enforcement_mode(pool: &SqlitePool, run: &Run) -> RolloutContractEnforcementMode {
    match effective_preflight_policy(pool, run, Utc::now()).await {
        Ok(p) if p.failures.is_empty() => p.enforcement_mode,
        _ => RolloutContractEnforcementMode::Enforce,
    }
}

#[derive(Clone, Debug)]
struct EffectivePreflightPolicy {
    enforcement_mode: RolloutContractEnforcementMode,
    enforcement_mode_reason_code: Option<String>,
    enforcement_mode_supplied: bool,
    active_waiver: Option<serde_json::Value>,
    failures: Vec<String>,
    diagnostics: Vec<String>,
}

async fn effective_preflight_policy(
    pool: &SqlitePool,
    run: &Run,
    now: DateTime<Utc>,
) -> Result<EffectivePreflightPolicy> {
    let mut policy = EffectivePreflightPolicy {
        enforcement_mode: default_rollout_contract_enforcement_mode(),
        enforcement_mode_reason_code: None,
        enforcement_mode_supplied: false,
        active_waiver: None,
        failures: Vec::new(),
        diagnostics: Vec::new(),
    };
    let Some(preflight) = rollout_preflight_policy_value(run)? else { return Ok(policy) };
    let Some(object) = preflight.as_object() else {
        policy.failures.push("invalid_rollout_contract_preflight_policy: must be an object".into());
        return Ok(policy);
    };

    if let Some(mode_val) = object.get("enforcement_mode") {
        match validated_policy_record(pool, mode_val, "enforcement_mode", now).await? {
            PolicyRecordValidation::Valid(record) => {
                let Some(mode_str) = record.get("mode").and_then(|v| v.as_str()) else {
                    policy.failures.push("invalid_enforcement_mode: enforcement_mode.mode is required".into());
                    return Ok(policy);
                };
                let Some(parsed) = parse_enforcement_mode(mode_str) else {
                    policy.failures.push(format!("invalid_enforcement_mode: {mode_str:?} not in {ALLOWED_ENFORCEMENT_MODES:?}"));
                    return Ok(policy);
                };
                policy.enforcement_mode = parsed;
                policy.enforcement_mode_supplied = true;
                policy.enforcement_mode_reason_code = record.get("reason_code").and_then(|v| v.as_str()).map(str::to_string);
                policy.diagnostics.push(format!(
                    "rollout contract enforcement mode supplied by audited run-start policy: {}",
                    policy.enforcement_mode
                ));
            }
            PolicyRecordValidation::Invalid(f) => policy.failures.extend(f),
        }
    }

    if let Some(waiver_val) = object.get("waiver") {
        match validated_policy_record(pool, waiver_val, "waiver", now).await? {
            PolicyRecordValidation::Valid(record) => {
                if record.get("state").and_then(|v| v.as_str()) != Some("active") {
                    policy.failures.push("invalid_waiver.state: waiver.state must be 'active'".into());
                }
                if record.get("decision").and_then(|v| v.as_str()) != Some("waive") {
                    policy.failures.push("invalid_waiver.decision: waiver.decision must be 'waive'".into());
                }
                if policy.failures.is_empty() {
                    policy.active_waiver = Some(serde_json::Value::Object(record));
                    policy.diagnostics.push("valid scheduling-time rollout contract waiver accepted".into());
                }
            }
            PolicyRecordValidation::Invalid(f) => policy.failures.extend(f),
        }
    }
    Ok(policy)
}

enum PolicyRecordValidation {
    Valid(serde_json::Map<String, serde_json::Value>),
    Invalid(Vec<String>),
}

fn rollout_preflight_policy_value(run: &Run) -> Result<Option<serde_json::Value>> {
    let Some(raw) = run.delivery_preflight_json.as_deref().filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_str(raw).context("parse delivery_preflight_json")?;
    Ok(value.get(ROLLOUT_PREFLIGHT_POLICY_KEY).or_else(|| value.get("rollout_contract")).cloned())
}

async fn validated_policy_record(
    pool: &SqlitePool,
    value: &serde_json::Value,
    context: &str,
    now: DateTime<Utc>,
) -> Result<PolicyRecordValidation> {
    let Some(object) = value.as_object() else {
        return Ok(PolicyRecordValidation::Invalid(vec![format!("invalid_{context}: must be an object")]));
    };
    let mut failures = check_secret_like_values(value, context);
    if object.get("authorized").and_then(|v| v.as_bool()) != Some(true) {
        failures.push(format!("invalid_{context}.authorized: must be true for scheduling-time rollout policy"));
    }
    for field in ["principal_id", "audit_event_id", "reason_code"] {
        if !object.get(field).and_then(|v| v.as_str()).is_some_and(|s| !s.trim().is_empty()) {
            failures.push(format!("missing_{context}.{field}: must be a non-empty string"));
        }
    }
    let enforce_record = context == "enforcement_mode"
        && object.get("mode").and_then(|v| v.as_str()) == Some("enforce");
    if !enforce_record {
        if let (Some(pid), Some(eid)) = (
            object.get("principal_id").and_then(|v| v.as_str()),
            object.get("audit_event_id").and_then(|v| v.as_str()),
        ) {
            let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT command_type, caller_principal_id, caller_principal_class FROM command_journal WHERE id = ?1",
            )
            .bind(eid)
            .fetch_optional(pool)
            .await
            .context("lookup rollout policy audit_event_id in command_journal")?;
            match row {
                Some((cmd, Some(caller_id), Some(caller_class))) => {
                    if !matches!(cmd.as_str(), "StartRun" | "command.StartRun") {
                        failures.push(format!("invalid_{context}.audit_event_id: command journal entry must be a StartRun command"));
                    }
                    if caller_class != "operator" {
                        failures.push(format!("invalid_{context}.audit_event_id: command journal principal class must be operator"));
                    }
                    if caller_id.trim().is_empty() || caller_id != pid {
                        failures.push(format!("invalid_{context}.audit_event_id: command journal principal does not match principal_id"));
                    }
                }
                Some(_) => failures.push(format!("invalid_{context}.audit_event_id: command journal entry must include operator principal identity")),
                None => failures.push(format!("missing_{context}.audit_event_id: command journal entry not found")),
            }
        }
    }
    match object.get("expires_at").and_then(|v| v.as_str()) {
        Some(ts) => match DateTime::parse_from_rfc3339(ts) {
            Ok(dt) if dt.with_timezone(&Utc) > now => {}
            Ok(_) => failures.push(format!("expired_{context}: expires_at must be later than scheduling time")),
            Err(_) => failures.push(format!("invalid_{context}.expires_at: must be an ISO-8601 timestamp string")),
        },
        None => failures.push(format!("missing_{context}.expires_at: TTL-bound rollout policy requires expires_at")),
    }
    Ok(if failures.is_empty() {
        PolicyRecordValidation::Valid(object.clone())
    } else {
        PolicyRecordValidation::Invalid(failures)
    })
}

fn evaluate_terminal_check(check: StoredRolloutContractCheck) -> RolloutContractPreflightEvaluation {
    let green = check.lifecycle_state == RolloutContractLifecycleState::Terminal
        && matches!(
            (&check.status, &check.decision),
            (RolloutContractStatus::Pass, RolloutContractDecision::Release)
                | (RolloutContractStatus::Waived, RolloutContractDecision::Waive)
                | (RolloutContractStatus::NotApplicable, RolloutContractDecision::NotApplicable)
        );
    let disabled = check.enforcement_mode == RolloutContractEnforcementMode::Disabled;
    let cancelled = check.status == RolloutContractStatus::Cancelled;
    let action = if cancelled {
        RolloutContractPreflightAction::Hold
    } else if green || disabled || check.enforcement_mode == RolloutContractEnforcementMode::Permissive {
        RolloutContractPreflightAction::Allow
    } else {
        RolloutContractPreflightAction::Hold
    };
    RolloutContractPreflightEvaluation {
        would_block: cancelled || (!green && !disabled),
        action,
        check,
    }
}

fn append_rollout_contract_operational_metric_diagnostics(
    diagnostics: &mut Vec<String>,
    proposal_id: &str,
    status: &RolloutContractStatus,
    enforcement_mode: &RolloutContractEnforcementMode,
    failure_reasons: &[String],
    declared_operational_metrics: &[String],
) {
    let status_str = status.to_string();
    let mode_str = enforcement_mode.to_string();
    let would_block = !matches!(status_str.as_str(), "pass" | "waived" | "not_applicable");
    let first_reason = |default| sanitize_metric_label(failure_reasons.first().map(String::as_str).unwrap_or(default));

    let labels: Vec<&str> = if failure_reasons.is_empty() {
        vec!["none"]
    } else {
        failure_reasons.iter().map(String::as_str).collect()
    };
    for reason in labels {
        diagnostics.push(format!(
            "metric:rollout_contract_lint_total{{proposal_id=\"{proposal_id}\",status=\"{status_str}\",failure_reason=\"{}\"}}=1",
            sanitize_metric_label(reason)
        ));
    }
    diagnostics.push(format!(
        "metric:rollout_contract_enforcement_mode_total{{proposal_id=\"{proposal_id}\",mode=\"{mode_str}\"}}=1"
    ));
    if mode_str == "permissive" {
        diagnostics.push(format!(
            "metric:rollout_contract_permissive_dogfood_total{{proposal_id=\"{proposal_id}\",status=\"{status_str}\",would_block=\"{would_block}\"}}=1"
        ));
    }
    if mode_str == "enforce" && would_block {
        diagnostics.push(format!(
            "metric:rollout_contract_run_start_block_total{{proposal_id=\"{proposal_id}\",reason=\"{}\",enforcement_mode=\"enforce\"}}=1",
            first_reason("rollout_contract_hold")
        ));
    }
    diagnostics.extend(declared_operational_metrics.iter().map(|m| format!("declared_operational_metric:{m}")));
    if *status == RolloutContractStatus::Waived {
        diagnostics.push(format!(
            "metric:rollout_contract_waiver_total{{proposal_id=\"{proposal_id}\",reason=\"{}\",waiver_state=\"active\"}}=1",
            first_reason("scheduling_time_waiver")
        ));
    }
    if *status == RolloutContractStatus::Cancelled {
        diagnostics.push(format!(
            "metric:rollout_contract_preflight_cancelled_total{{proposal_id=\"{proposal_id}\",reason=\"{}\"}}=1",
            first_reason("rollout_contract_preflight_cancelled")
        ));
    }
    if failure_reasons.iter().any(|r| r == "rollout_contract_preflight_retry_exhausted") {
        diagnostics.push(format!(
            "metric:rollout_contract_retry_exhausted_total{{proposal_id=\"{proposal_id}\",failure_class=\"infrastructure\"}}=1"
        ));
    }
    if failure_reasons.iter().any(|r| r == "stale_rollout_contract_projection" || r == "tamper_detected_rollout_contract_projection") {
        let integrity = if failure_reasons.iter().any(|r| r == "tamper_detected_rollout_contract_projection") {
            "tamper_suspect"
        } else {
            "stale"
        };
        diagnostics.push(format!(
            "metric:rollout_contract_tamper_or_stale_projection_total{{proposal_id=\"{proposal_id}\",projection_integrity=\"{integrity}\"}}=1"
        ));
    }
}

fn sanitize_metric_label(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':') { c } else { '_' })
        .collect()
}

fn bounded_diagnostic(message: String) -> String {
    const MAX_CHARS: usize = 768;
    if message.chars().count() <= MAX_CHARS {
        return message;
    }
    let mut out: String = message.chars().take(MAX_CHARS - 12).collect();
    out.push_str("...<truncated>");
    out
}

fn scrub_diagnostics_for_run(run: &Run, diagnostics: Vec<String>) -> (Vec<String>, String) {
    let trimmed = run.workspace_root.trim_end_matches('/');
    let mut redacted = false;
    let out = diagnostics
        .into_iter()
        .map(|mut msg| {
            if !trimmed.is_empty() && msg.contains(trimmed) {
                msg = msg.replace(trimmed, "<workspace>");
                redacted = true;
            }
            bounded_diagnostic(msg)
        })
        .collect();
    (out, if redacted { "partial" } else { "none" }.to_string())
}

async fn upsert_linted_contract_check(
    pool: &SqlitePool,
    run: &Run,
    approved_proposal: &Artifact,
    policy: &EffectivePreflightPolicy,
    retry_count: i64,
) -> Result<Option<StoredRolloutContractCheck>> {
    let verified = verified_p039_approved_proposal(pool, run, Some(approved_proposal)).await?;
    let path = match &verified {
        Some((p, _)) => p.clone(),
        None => match rollout_input_path(run, approved_proposal) {
            Ok(p) => p,
            Err(err) => {
                return record_invalid_artifact_check(
                    pool, run, approved_proposal, policy.enforcement_mode.clone(), retry_count,
                    "unsafe_approved_proposal_artifact_path",
                    format!("approved proposal artifact path rejected: {err}"),
                ).await.map(Some);
            }
        },
    };
    let data = match verified {
        Some((_, d)) => d,
        None => match read_proposal_input(pool, run, approved_proposal, &path).await {
            Ok(d) => d,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return record_invalid_artifact_check(
                    pool, run, approved_proposal, policy.enforcement_mode.clone(), retry_count,
                    "invalid_approved_proposal_artifact",
                    format!("read approved proposal artifact {}: {err}", path.display()),
                ).await.map(Some);
            }
        },
    };
    let proposal_value: serde_json::Value = match serde_json::from_slice(&data) {
        Ok(v) => v,
        Err(err) => {
            return record_invalid_artifact_check(
                pool, run, approved_proposal, policy.enforcement_mode.clone(), retry_count,
                "invalid_approved_proposal_artifact",
                format!("parse approved proposal artifact {}: {err}", path.display()),
            ).await.map(Some);
        }
    };
    let metadata = proposal_metadata_from_value(approved_proposal, &proposal_value);
    let Some(contract_source) = extract_rollout_contract_source(&proposal_value, &path, &run.workspace_root)? else {
        return Ok(None);
    };
    let mut lint = lint_rollout_contract(&contract_source.contract, &run.workspace_root);
    lint.failures.extend(contract_source.extraction_failures);
    let cutover = effective_cutover_decision(run, &lint, policy);
    let enforcement_mode = cutover.enforcement_mode;
    let (status, decision, failure_reasons, mut diagnostics) = if lint.failures.is_empty() {
        let (status, decision, label) = match (cutover.grandfathered_not_applicable, lint.applicability.as_deref()) {
            (true, _) => (RolloutContractStatus::NotApplicable, RolloutContractDecision::NotApplicable, "grandfathered before cutover"),
            (_, Some("not_applicable")) => (RolloutContractStatus::NotApplicable, RolloutContractDecision::NotApplicable, "not_applicable"),
            _ => (RolloutContractStatus::Pass, RolloutContractDecision::Release, "passed"),
        };
        (status, decision, Vec::new(), vec![format!("rollout_contract_v1 {label} source={}", contract_source.source)])
    } else {
        (
            RolloutContractStatus::Fail,
            RolloutContractDecision::Hold,
            lint.failures.clone(),
            vec![format!("rollout_contract_v1 failed source={} failures={}", contract_source.source, lint.failures.len())],
        )
    };
    diagnostics.extend(cutover.diagnostics);
    append_rollout_contract_operational_metric_diagnostics(
        &mut diagnostics, &metadata.proposal_id, &status, &enforcement_mode, &failure_reasons, &lint.operational_metrics,
    );
    let (diagnostics, redaction_state) = scrub_diagnostics_for_run(run, diagnostics);
    let input = UpsertRolloutContractCheck {
        id: Uuid::new_v4(),
        run_id: run.id.inner(),
        proposal_id: metadata.proposal_id,
        proposal_revision_id: metadata.proposal_revision_id,
        proposal_content_hash: proposal_content_hash(&data),
        contract_object_hash: hash_json_value(&contract_source.contract),
        content_snapshot_id: approved_proposal.id.to_string(),
        checker_version: CHECKER_VERSION.to_string(),
        status,
        decision,
        lifecycle_state: RolloutContractLifecycleState::Terminal,
        enforcement_mode,
        failure_reasons,
        diagnostics,
        waiver: None,
        rollback_disposition: lint.rollback_disposition,
        projection_integrity: ProjectionIntegrity::Valid,
        cutover_policy_revision: lint.cutover_policy_revision,
        redaction_state,
        retry_count,
        preflight_timeout_seconds: PREFLIGHT_TIMEOUT_SECONDS,
    };
    rollout_contract_checks::upsert_rollout_contract_check(pool, &input, Utc::now()).await.map(Some)
}

// boundary-no-op: preflight simplification preserves all terminal decisions, policy validation, and diagnostic redaction.
enum PreflightOutcome<'a> {
    Disabled(&'a EffectivePreflightPolicy),
    Waived(serde_json::Value),
    Invalid { failures: Vec<String>, diagnostics: Vec<String> },
    Missing,
    Timeout,
    RetryExhausted(&'a anyhow::Error),
    Cancelled,
}

async fn record_preflight_outcome(
    pool: &SqlitePool,
    run: &Run,
    approved_proposal: Option<&Artifact>,
    enforcement_mode: RolloutContractEnforcementMode,
    retry_count: i64,
    outcome: PreflightOutcome<'_>,
) -> Result<StoredRolloutContractCheck> {
    let metadata = proposal_metadata_from_artifact(pool,run,approved_proposal).await?
        .unwrap_or_else(ProposalMetadata::unknown);
    let mut waiver = None;
    let (status, failure_reasons, mut diagnostics) = match outcome {
        PreflightOutcome::Disabled(policy) => (
            RolloutContractStatus::NotApplicable,
            vec![],
            disabled_policy_diagnostics(policy),
        ),
        PreflightOutcome::Waived(val) => {
            waiver = Some(val);
            (RolloutContractStatus::Waived, vec![], vec!["scheduling-time rollout contract waiver accepted".into()])
        }
        PreflightOutcome::Invalid { failures, diagnostics } => (RolloutContractStatus::Fail, failures, diagnostics),
        PreflightOutcome::Missing => (
            RolloutContractStatus::MissingContract,
            vec!["missing_rollout_contract_check".into()],
            vec!["implementation_run_start_rollout_contract_preflight did not find a terminal rollout_contract_check_v1 record".into()],
        ),
        PreflightOutcome::Timeout => (
            RolloutContractStatus::Timeout,
            vec!["rollout_contract_preflight_timeout".into()],
            vec![format!("implementation_run_start_rollout_contract_preflight exceeded {PREFLIGHT_TIMEOUT_SECONDS}s")],
        ),
        PreflightOutcome::RetryExhausted(err) => (
            RolloutContractStatus::Fail,
            vec!["rollout_contract_preflight_retry_exhausted".into()],
            vec![format!("implementation_run_start_rollout_contract_preflight exhausted {retry_count} infrastructure retries: {err}")],
        ),
        PreflightOutcome::Cancelled => (
            RolloutContractStatus::Cancelled,
            vec!["rollout_contract_preflight_cancelled".into()],
            vec![format!(
                "implementation_run_start_rollout_contract_preflight observed cancellation_requested_at={}",
                run.cancellation_requested_at.map(|t| t.to_rfc3339()).unwrap_or_else(|| "unknown".into())
            )],
        ),
    };
    let decision = match status {
        RolloutContractStatus::NotApplicable => RolloutContractDecision::NotApplicable,
        RolloutContractStatus::Waived => RolloutContractDecision::Waive,
        _ => RolloutContractDecision::Hold,
    };
    let projection_integrity = if status == RolloutContractStatus::MissingContract {
        ProjectionIntegrity::Stale
    } else {
        ProjectionIntegrity::Valid
    };
    append_rollout_contract_operational_metric_diagnostics(
        &mut diagnostics, &metadata.proposal_id, &status, &enforcement_mode, &failure_reasons, &[],
    );
    let (diagnostics, redaction_state) = scrub_diagnostics_for_run(run, diagnostics);
    let input = UpsertRolloutContractCheck {
        id: Uuid::new_v4(),
        run_id: run.id.inner(),
        proposal_id: metadata.proposal_id,
        proposal_revision_id: metadata.proposal_revision_id,
        proposal_content_hash: approved_proposal
            .and_then(|a| a.checksum_sha256.as_ref())
            .map(|h| format!("sha256:{h}"))
            .unwrap_or_else(|| DEFAULT_PROPOSAL_CONTENT_HASH.into()),
        contract_object_hash: metadata.contract_object_hash,
        content_snapshot_id: approved_proposal.map(|a| a.id.to_string()).unwrap_or(metadata.content_snapshot_id),
        checker_version: CHECKER_VERSION.into(),
        status,
        decision,
        lifecycle_state: RolloutContractLifecycleState::Terminal,
        enforcement_mode,
        failure_reasons,
        diagnostics,
        waiver,
        rollback_disposition: default_rollback_disposition(),
        projection_integrity,
        cutover_policy_revision: None,
        redaction_state,
        retry_count,
        preflight_timeout_seconds: PREFLIGHT_TIMEOUT_SECONDS,
    };
    rollout_contract_checks::upsert_rollout_contract_check(pool, &input, Utc::now()).await
}

fn disabled_policy_diagnostics(policy: &EffectivePreflightPolicy) -> Vec<String> {
    let mut diagnostics = if policy.diagnostics.is_empty() {
        vec!["rollout contract enforcement mode disabled".into()]
    } else {
        policy.diagnostics.clone()
    };
    if let Some(code) = &policy.enforcement_mode_reason_code {
        diagnostics.push(format!("rollout_contract_enforcement_mode_reason={code}"));
    }
    diagnostics
}

async fn record_invalid_artifact_check(
    pool: &SqlitePool,
    run: &Run,
    artifact: &Artifact,
    mode: RolloutContractEnforcementMode,
    retry_count: i64,
    reason: &str,
    diagnostic: String,
) -> Result<StoredRolloutContractCheck> {
    record_preflight_outcome(
        pool, run, Some(artifact), mode, retry_count,
        PreflightOutcome::Invalid {
            failures: vec![reason.to_string()],
            diagnostics: vec![bounded_diagnostic(diagnostic)],
        },
    )
    .await
}

pub(crate) async fn persist_proposal_current_rollout_contract_hold(
    pool: &SqlitePool,
    run: &Run,
    proposal_current: &Artifact,
    retry_count: i64,
) -> Result<Option<StoredRolloutContractCheck>> {
    let proposal_path = match rollout_input_path(run, proposal_current) {
        Ok(path) => path,
        Err(error) => {
            let mode = terminal_failure_enforcement_mode(pool, run).await;
            let check = record_invalid_artifact_check(
                pool, run, proposal_current, mode, retry_count,
                "unsafe_proposal_current_artifact_path",
                format!("proposal_current artifact path rejected before approved_proposal snapshot: {error}"),
            ).await?;
            write_rollout_contract_check_projection(run, &check)?;
            return Ok(Some(check));
        }
    };
    let data = match read_proposal_input(pool, run, proposal_current, &proposal_path).await {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            let mode = terminal_failure_enforcement_mode(pool, run).await;
            let check = record_invalid_artifact_check(
                pool, run, proposal_current, mode, retry_count,
                "invalid_proposal_current_artifact",
                format!("read proposal_current artifact {} before approved_proposal snapshot: {error}", proposal_path.display()),
            ).await?;
            write_rollout_contract_check_projection(run, &check)?;
            return Ok(Some(check));
        }
    };
    let failures = proposal_current_freeze_readiness_failures(&data, &proposal_path, &run.workspace_root)?;
    if failures.is_empty() {
        return Ok(None);
    }
    let mode = terminal_failure_enforcement_mode(pool, run).await;
    let diag = bounded_diagnostic(format!(
        "proposal_current failed implementation freeze readiness before approved_proposal snapshot path={} failures={}",
        proposal_path.display(), failures.join(",")
    ));
    let check = record_preflight_outcome(
        pool, run, Some(proposal_current), mode, retry_count,
        PreflightOutcome::Invalid { failures, diagnostics: vec![diag] },
    ).await?;
    write_rollout_contract_check_projection(run, &check)?;
    Ok(Some(check))
}

#[derive(Clone, Debug)]
struct ProjectionDrift {
    status: RolloutContractStatus,
    projection_integrity: ProjectionIntegrity,
    failure_reason: String,
    diagnostics: Vec<String>,
}

async fn upsert_derived_check(
    pool: &SqlitePool,
    previous: &StoredRolloutContractCheck,
    identity: Option<&CurrentContractIdentity>,
    status: RolloutContractStatus,
    projection_integrity: ProjectionIntegrity,
    failure_reasons: Vec<String>,
    mut diagnostics: Vec<String>,
    retry_count: i64,
) -> Result<StoredRolloutContractCheck> {
    let pid = identity.map(|i| &i.proposal_id).unwrap_or(&previous.proposal_id);
    append_rollout_contract_operational_metric_diagnostics(
        &mut diagnostics, pid, &status, &previous.enforcement_mode, &failure_reasons, &[],
    );
    let input = UpsertRolloutContractCheck {
        id: Uuid::new_v4(),
        run_id: previous.run_id,
        proposal_id: pid.clone(),
        proposal_revision_id: identity.map_or_else(|| previous.proposal_revision_id.clone(), |i| i.proposal_revision_id.clone()),
        proposal_content_hash: identity.map_or_else(|| previous.proposal_content_hash.clone(), |i| i.proposal_content_hash.clone()),
        contract_object_hash: identity.map_or_else(|| previous.contract_object_hash.clone(), |i| i.contract_object_hash.clone()),
        content_snapshot_id: identity.map_or_else(|| previous.content_snapshot_id.clone(), |i| i.content_snapshot_id.clone()),
        checker_version: CHECKER_VERSION.into(),
        status,
        decision: RolloutContractDecision::Hold,
        lifecycle_state: RolloutContractLifecycleState::Terminal,
        enforcement_mode: previous.enforcement_mode.clone(),
        failure_reasons,
        diagnostics,
        waiver: previous.waiver.clone(),
        rollback_disposition: previous.rollback_disposition.clone(),
        projection_integrity,
        cutover_policy_revision: previous.cutover_policy_revision.clone(),
        redaction_state: previous.redaction_state.clone(),
        retry_count: previous.retry_count.max(retry_count),
        preflight_timeout_seconds: previous.preflight_timeout_seconds,
    };
    rollout_contract_checks::upsert_rollout_contract_check(pool, &input, Utc::now()).await
}

async fn upsert_projection_integrity_check(
    pool: &SqlitePool,
    previous: &StoredRolloutContractCheck,
    drift: ProjectionDrift,
    retry_count: i64,
) -> Result<StoredRolloutContractCheck> {
    upsert_derived_check(
        pool, previous, None, drift.status, drift.projection_integrity,
        vec![drift.failure_reason], drift.diagnostics, retry_count,
    ).await
}

async fn upsert_hash_drift_contract_check(
    pool: &SqlitePool,
    previous: &StoredRolloutContractCheck,
    drift: &ContractIdentityDrift,
    retry_count: i64,
) -> Result<StoredRolloutContractCheck> {
    let diag = vec![format!(
        "rollout_contract_check terminal record does not match current approved proposal artifact mismatches={}",
        drift.mismatches.join(",")
    )];
    upsert_derived_check(
        pool, previous, Some(&drift.identity), RolloutContractStatus::Stale, ProjectionIntegrity::Stale,
        vec!["stale_rollout_contract_check_hash_drift".into()], diag, retry_count,
    ).await
}

#[derive(Clone, Debug)]
struct RolloutContractSource {
    contract: serde_json::Value,
    source: String,
    extraction_failures: Vec<String>,
}

pub(crate) fn approved_proposal_rollout_contract_lint_failures(
    data: &[u8],
    proposal_path: &Path,
    workspace_root: &str,
) -> Result<Vec<String>> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(data) else {
        return Ok(vec!["invalid_approved_proposal_artifact".into()]);
    };
    let Some(src) = extract_rollout_contract_source(&val, proposal_path, workspace_root)? else {
        return Ok(vec!["missing_rollout_contract_check".into()]);
    };
    let mut lint = lint_rollout_contract(&src.contract, workspace_root);
    lint.failures.extend(src.extraction_failures);
    Ok(lint.failures)
}

pub(crate) fn proposal_current_freeze_readiness_prompt_example() -> serde_json::Value {
    serde_json::json!({
        "schema_version": ROLLOUT_CONTRACT_SCHEMA_VERSION,
        "applicability": "required",
        "gate_aliases": ["proposal-NNN", "pNNN"],
        "commands": { "allowlist": ["./scripts/test-gate.sh proposal-NNN"] },
        "migrations": {
            "not_applicable": true,
            "justification": "No schema migration is required for this proposal."
        },
        "metrics": {
            "adoption_metric": "proposal_specific_adoption_metric",
            "operational_metrics": ["proposal_specific_operational_metric_total{outcome}"]
        },
        "readback_lanes": ["run_report", "mcp", "release_receipt", "graphql"],
        "readback_fields": REQUIRED_OPERATOR_READBACK_FIELDS,
        "readback_fixture": "docs/evidence/rollout-contract/operator-readback/pNNN-full-surface.fixture.json",
        "operator_report_fields": REQUIRED_OPERATOR_READBACK_FIELDS,
        "hold_conditions": [],
        "rollback_disposition": { "mode": "reviewed_code_revert", "data_loss_risk": "none", "steps": [] },
        "decision_vocabulary": ["pass", "fail", "waived", "not_applicable", "timeout"],
        "negative_fixtures": { "invalid_contract": "docs/evidence/rollout-contract/negative/pNNN-invalid-contract.json" }
    })
}

pub(crate) fn proposal_current_freeze_readiness_failures(
    data: &[u8],
    proposal_path: &Path,
    workspace_root: &str,
) -> Result<Vec<String>> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(data) else {
        return Ok(vec!["invalid_proposal_current_artifact".into()]);
    };
    let Some(src) = extract_rollout_contract_source(&val, proposal_path, workspace_root)? else {
        return Ok(vec!["missing_rollout_contract_check".into()]);
    };
    let mut lint = lint_rollout_contract(&src.contract, workspace_root);
    lint.failures.extend(src.extraction_failures);
    for (failure_prefix, path) in collect_declared_fixture_specs(&src.contract) {
        if missing_rollout_fixture_path_is_materializable(&path, workspace_root) {
            lint.failures.retain(|f| !f.starts_with(&failure_prefix));
        }
    }
    Ok(lint.failures)
}

fn collect_declared_fixture_specs(contract: &serde_json::Value) -> Vec<(String, String)> {
    let Some(obj) = contract.as_object() else { return Vec::new() };
    let mut specs = Vec::new();
    if let Some(p) = obj.get("readback_fixture").and_then(serde_json::Value::as_str) {
        specs.push(("missing_fixture_path: readback_fixture".into(), p.to_string()));
    }
    if let Some(neg) = obj.get("negative_fixtures").and_then(serde_json::Value::as_object) {
        for (k, v) in neg {
            if let Some(p) = v.as_str() {
                specs.push((format!("missing_fixture_path: negative_fixtures.{k}"), p.to_string()));
            }
        }
    }
    specs
}

pub(crate) fn materialize_missing_rollout_contract_fixture_placeholders(
    data: &[u8],
    proposal_path: &Path,
    workspace_root: &str,
) -> Result<Vec<PathBuf>> {
    let Ok(proposal_value) = serde_json::from_slice::<serde_json::Value>(data) else { return Ok(Vec::new()) };
    let Some(src) = extract_rollout_contract_source(&proposal_value, proposal_path, workspace_root)? else {
        return Ok(Vec::new());
    };
    let mut materialized = Vec::new();
    for (prefix, relative_path) in collect_declared_fixture_specs(&src.contract) {
        if !missing_rollout_fixture_path_is_materializable(&relative_path, workspace_root) {
            continue;
        }
        let target = Path::new(workspace_root).join(&relative_path);
        if target.exists() {
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("create rollout contract fixture placeholder directory {}", parent.display())
            })?;
        }
        let content = if prefix.ends_with("readback_fixture") {
            rollout_readback_placeholder(&proposal_value, &relative_path)
        } else {
            let name = prefix.strip_prefix("missing_fixture_path: negative_fixtures.").unwrap_or("unknown");
            rollout_negative_fixture_placeholder(&proposal_value, &format!("negative:{name}"))
        };
        std::fs::write(&target, serde_json::to_vec_pretty(&content)?).with_context(|| {
            format!("write rollout contract fixture placeholder {}", target.display())
        })?;
        if let Err(failures) = canonical_repo_path(
            &relative_path, "rollout_contract_fixture_placeholder", workspace_root, FIXTURE_ROOT,
        ) {
            let _ = std::fs::remove_file(&target);
            anyhow::bail!("materialized rollout contract fixture placeholder failed safety check: {}", failures.join("; "));
        }
        materialized.push(target);
    }
    Ok(materialized)
}

#[derive(Clone, Debug)]
struct RolloutContractLint {
    failures: Vec<String>,
    applicability: Option<String>,
    operational_metrics: Vec<String>,
    cutover_policy_revision: Option<String>,
    cutover_enforcement_mode: Option<RolloutContractEnforcementMode>,
    cutover_effective_at: Option<DateTime<Utc>>,
    cutover_applicable_to: Option<String>,
    cutover_grandfathered_rendering: Option<String>,
    rollback_disposition: serde_json::Value,
}

impl Default for RolloutContractLint {
    fn default() -> Self {
        Self {
            failures: Vec::new(),
            applicability: None,
            operational_metrics: Vec::new(),
            cutover_policy_revision: None,
            cutover_enforcement_mode: None,
            cutover_effective_at: None,
            cutover_applicable_to: None,
            cutover_grandfathered_rendering: None,
            rollback_disposition: default_rollback_disposition(),
        }
    }
}

#[derive(Clone, Debug)]
struct EffectiveCutoverDecision {
    enforcement_mode: RolloutContractEnforcementMode,
    grandfathered_not_applicable: bool,
    diagnostics: Vec<String>,
}

fn effective_cutover_decision(
    run: &Run,
    lint: &RolloutContractLint,
    policy: &EffectivePreflightPolicy,
) -> EffectiveCutoverDecision {
    if policy.enforcement_mode_supplied {
        return EffectiveCutoverDecision {
            enforcement_mode: policy.enforcement_mode.clone(),
            grandfathered_not_applicable: false,
            diagnostics: Vec::new(),
        };
    }
    let Some(effective_at) = lint.cutover_effective_at else {
        return EffectiveCutoverDecision {
            enforcement_mode: policy.enforcement_mode.clone(),
            grandfathered_not_applicable: false,
            diagnostics: vec!["rollout_contract_default_enforcement_mode=enforce".into()],
        };
    };
    if lint.cutover_applicable_to.as_deref() == Some("post_ready_implementation_starts")
        && run.started_at < effective_at
    {
        return EffectiveCutoverDecision {
            enforcement_mode: policy.enforcement_mode.clone(),
            grandfathered_not_applicable: lint.cutover_grandfathered_rendering.as_deref() == Some("not_applicable"),
            diagnostics: vec![format!("rollout_contract_cutover_grandfathered_until={}", effective_at.to_rfc3339())],
        };
    }
    let mode = lint.cutover_enforcement_mode.clone().unwrap_or_else(|| policy.enforcement_mode.clone());
    EffectiveCutoverDecision {
        diagnostics: vec![format!(
            "rollout_contract_cutover_applied revision={} mode={mode}",
            lint.cutover_policy_revision.as_deref().unwrap_or("unknown"),
        )],
        enforcement_mode: mode,
        grandfathered_not_applicable: false,
    }
}

fn review_context_retired_sidecar_is_absent(workspace_root: &str) -> bool {
    let mut candidate = std::path::Path::new(workspace_root).to_path_buf();
    for component in std::path::Path::new("docs/proposals/113/rollout-contract.json").components() {
        candidate.push(component);
        match std::fs::symlink_metadata(&candidate) {
            // An existing (including dangling) symlink must reach the original
            // canonical-path validation rather than be hidden by fallback.
            Ok(metadata) if metadata.file_type().is_symlink() => return false,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    false
}

fn extract_rollout_contract_source(
    proposal: &serde_json::Value,
    proposal_path: &Path,
    workspace_root: &str,
) -> Result<Option<RolloutContractSource>> {
    let Some(object) = proposal.as_object() else { return Ok(None) };
    let nested_inline = object.get("rollout").and_then(serde_json::Value::as_object).and_then(|r| r.get("rollout_contract_v1"));
    let is_top_level_contract = object.get("schema_version").and_then(|v| v.as_str()) == Some(ROLLOUT_CONTRACT_SCHEMA_VERSION);
    let has_inline = is_top_level_contract
        || nested_inline.is_some()
        || ["rollout_contract_v1", "inline_rollout_contract_v1", "p084_self_contract"].iter().any(|k| object.contains_key(*k));
    if has_inline && object.contains_key("rollout_contract_sidecar") {
        return Ok(Some(extraction_failure_contract(
            vec!["duplicate_source: inline rollout contract and rollout_contract_sidecar keys are both present".into()],
            "duplicate_source",
        )));
    }
    if is_top_level_contract {
        return Ok(Some(RolloutContractSource {
            contract: proposal.clone(),
            source: proposal_path.display().to_string(),
            extraction_failures: Vec::new(),
        }));
    }
    if let (Some(canonical), Some(legacy)) = (object.get("rollout_contract_v1"), object.get("inline_rollout_contract_v1")) {
        if canonical != legacy {
            return Ok(Some(extraction_failure_contract(
                vec!["duplicate_source: rollout_contract_v1 and legacy inline_rollout_contract_v1 keys are both present with different values".into()],
                "duplicate_source",
            )));
        }
    }
    for (fragment, candidate) in [
        ("rollout_contract_v1", object.get("rollout_contract_v1")),
        ("inline_rollout_contract_v1", object.get("inline_rollout_contract_v1")),
        ("rollout.rollout_contract_v1", nested_inline),
    ] {
        if let Some(inline) = candidate {
            return Ok(Some(RolloutContractSource {
                contract: inline.clone(),
                source: format!("{}#{fragment}", proposal_path.display()),
                extraction_failures: Vec::new(),
            }));
        }
    }
    if let Some(self_contract) = object.get("p084_self_contract") {
        return Ok(Some(RolloutContractSource {
            contract: normalize_p084_self_contract(object, self_contract),
            source: format!("{}#p084_self_contract", proposal_path.display()),
            extraction_failures: Vec::new(),
        }));
    }
    let Some(sidecar) = object.get("rollout_contract_sidecar") else { return Ok(None) };
    let Some(sidecar_path) = sidecar.as_str() else {
        return Ok(Some(extraction_failure_contract(
            vec!["invalid_rollout_contract_sidecar: rollout_contract_sidecar must be a string".into()],
            "invalid_sidecar",
        )));
    };
    // Frozen approved payloads retain their original sidecar spelling after
    // proposal closeout. An existing workspace-owned legacy asset retains its
    // authority. Only genuine absence permits the exact compatibility fallback;
    // filesystem errors and unsafe legacy paths keep the original validation.
    let resolved_sidecar_path = match sidecar_path {
        "docs/proposals/113/rollout-contract.json"
            if review_context_retired_sidecar_is_absent(workspace_root) =>
            "docs/evidence/rollout-contract/review-context/rollout-contract.json",
        path => path,
    };
    let abs = match check_repo_path(resolved_sidecar_path, "rollout_contract_sidecar", workspace_root, SIDECAR_ROOTS, false) {
        Ok(p) => p,
        Err(failures) => return Ok(Some(extraction_failure_contract(failures, "unsafe_sidecar"))),
    };
    let data = match read_bounded_rollout_contract_input(&abs) {
        Ok(d) => d,
        Err(err) => return Ok(Some(extraction_failure_contract(
            vec![format!("sidecar_read_error: {}: {err}", abs.display())],
            "sidecar_read_error",
        ))),
    };
    match serde_json::from_slice(&data) {
        Ok(contract) => Ok(Some(RolloutContractSource {
            contract,
            source: sidecar_path.to_string(),
            extraction_failures: Vec::new(),
        })),
        Err(err) => Ok(Some(extraction_failure_contract(
            vec![format!("sidecar_invalid_json: {err}")],
            "sidecar_invalid_json",
        ))),
    }
}

fn extraction_failure_contract(failures: Vec<String>, source: &str) -> RolloutContractSource {
    RolloutContractSource {
        contract: serde_json::json!({ "schema_version": ROLLOUT_CONTRACT_SCHEMA_VERSION, "applicability": "required" }),
        extraction_failures: failures,
        source: source.into(),
    }
}

fn normalize_p084_self_contract(
    proposal: &serde_json::Map<String, serde_json::Value>,
    self_contract: &serde_json::Value,
) -> serde_json::Value {
    let mut contract = serde_json::Map::new();
    contract.insert("schema_version".into(), serde_json::json!(ROLLOUT_CONTRACT_SCHEMA_VERSION));
    for key in ["applicability", "gate_aliases", "readback_fixture", "readback_lanes", "rollback_disposition"] {
        if let Some(v) = self_contract.get(key) {
            contract.insert(key.into(), v.clone());
        }
    }
    if let Some(fields) = self_contract.get("required_report_fields") {
        contract.insert("readback_fields".into(), fields.clone());
        contract.insert("operator_report_fields".into(), fields.clone());
    }
    contract.insert("hold_conditions".into(), serde_json::json!([]));
    contract.insert("commands".into(), serde_json::json!({ "allowlist": ["./scripts/test-gate.sh proposal-084"] }));
    contract.insert("migrations".into(), serde_json::json!({
        "not_applicable": true,
        "justification": "P084 self-contract normalization does not require an additional migration."
    }));
    contract.insert("decision_vocabulary".into(), serde_json::json!(ALLOWED_DECISION_VOCABULARY));
    if let Some(metrics) = proposal.get("metrics").and_then(serde_json::Value::as_object) {
        let mut norm = serde_json::Map::new();
        if let Some(adoption) = metrics.get("adoption_metric") {
            if let Some(name) = adoption.get("name").and_then(|v| v.as_str()).or_else(|| adoption.as_str()) {
                norm.insert("adoption_metric".into(), serde_json::json!(name));
            }
        }
        if let Some(op) = metrics.get("operational_metrics") {
            norm.insert("operational_metrics".into(), op.clone());
        }
        contract.insert("metrics".into(), serde_json::Value::Object(norm));
    }
    if let Some(criteria) = proposal.get("acceptance_criteria").and_then(serde_json::Value::as_array) {
        let fixtures: serde_json::Map<String, serde_json::Value> = criteria
            .iter()
            .filter_map(|c| {
                Some((
                    c.get("id")?.as_str()?.to_string(),
                    serde_json::json!(c.get("negative_fixture")?.as_str()?),
                ))
            })
            .collect();
        if !fixtures.is_empty() {
            contract.insert("negative_fixtures".into(), serde_json::Value::Object(fixtures));
        }
    }
    serde_json::Value::Object(contract)
}

fn parse_enforcement_mode(mode: &str) -> Option<RolloutContractEnforcementMode> {
    match mode {
        "enforce" => Some(RolloutContractEnforcementMode::Enforce),
        "permissive" => Some(RolloutContractEnforcementMode::Permissive),
        "disabled" => Some(RolloutContractEnforcementMode::Disabled),
        _ => None,
    }
}

fn lint_rollout_contract(contract: &serde_json::Value, workspace_root: &str) -> RolloutContractLint {
    let Some(object) = contract.as_object() else {
        return RolloutContractLint {
            failures: vec!["invalid_json: top-level value must be a JSON object".into()],
            ..Default::default()
        };
    };
    let mut out = RolloutContractLint::default();
    out.failures.extend(check_unknown_fields(object, ALLOWED_TOP_LEVEL_FIELDS, "rollout_contract_v1"));
    out.failures.extend(check_secret_like_values(contract, "rollout_contract_v1"));

    match object.get("schema_version").and_then(|v| v.as_str()) {
        Some(ROLLOUT_CONTRACT_SCHEMA_VERSION) => {}
        Some(other) => out.failures.push(format!("invalid_schema_version: expected {ROLLOUT_CONTRACT_SCHEMA_VERSION:?}, got {other:?}")),
        None => out.failures.push("missing_schema_version: schema_version field is required".into()),
    }
    out.applicability = object.get("applicability").and_then(|v| v.as_str()).map(ToString::to_string);
    match out.applicability.as_deref() {
        Some("required") => {}
        Some("not_applicable") => {
            if object.get("not_applicable_justification").or_else(|| object.get("not_applicable_justifications")).is_none() {
                out.failures.push("missing_not_applicable_justification: applicability=not_applicable requires not_applicable_justification".into());
            }
            return out;
        }
        Some(other) => {
            out.failures.push(format!("invalid_applicability: {other:?} not in [\"not_applicable\", \"required\"]"));
            return out;
        }
        None => {
            out.failures.push("missing_applicability: applicability field is required".into());
            return out;
        }
    }

    for field in REQUIRED_WHEN_APPLICABLE {
        if !object.contains_key(*field) {
            out.failures.push(format!("missing_{field}: {field} is required when applicability=required"));
        }
    }

    let array_rules: &[(&str, bool, Option<&[&str]>)] = &[
        ("gate_aliases", true, None),
        ("readback_lanes", true, Some(ALLOWED_READBACK_LANES)),
        ("readback_fields", true, None),
        ("operator_report_fields", true, None),
        ("hold_conditions", false, None),
        ("decision_vocabulary", true, Some(ALLOWED_DECISION_VOCABULARY)),
    ];
    for &(field, non_empty, allowed_enum) in array_rules {
        if let Some(val) = object.get(field) {
            out.failures.extend(check_string_array(val, field, non_empty));
            if let (Some(allowed), Some(entries)) = (allowed_enum, val.as_array()) {
                for (idx, item) in entries.iter().enumerate() {
                    if let Some(s) = item.as_str().filter(|s| !allowed.contains(s)) {
                        out.failures.push(format!("invalid_{field}[{idx}]: {s:?} not in {allowed:?}"));
                    }
                }
            }
        }
    }
    for field in ["readback_fields", "operator_report_fields"] {
        if let Some(entries) = object.get(field).and_then(serde_json::Value::as_array) {
            for req in REQUIRED_OPERATOR_READBACK_FIELDS {
                if !entries.iter().any(|e| e.as_str() == Some(*req)) {
                    out.failures.push(format!("missing_{field}.{req}: {field} must include operator_readback_v1 field {req}"));
                }
            }
        }
    }
    if let Some(val) = object.get("hold_conditions_detail") {
        out.failures.extend(check_string_array_or_string_map(val, "hold_conditions_detail"));
    }

    if let Some(rd) = require_object(object.get("rollback_disposition"), "rollback_disposition", ALLOWED_ROLLBACK_FIELDS, &mut out.failures) {
        out.rollback_disposition = serde_json::Value::Object(rd.clone());
        for sub in ["mode", "data_loss_risk"] {
            if !rd.contains_key(sub) {
                out.failures.push(format!("missing_rollback_disposition.{sub}: rollback_disposition.{sub} is required"));
            }
        }
        if let Some(risk) = rd.get("data_loss_risk").and_then(|v| v.as_str()).filter(|r| !ALLOWED_DATA_LOSS_RISK.contains(r)) {
            out.failures.push(format!("invalid_rollback_disposition.data_loss_risk: {risk:?} not in {ALLOWED_DATA_LOSS_RISK:?}"));
        }
        if let Some(steps) = rd.get("steps") {
            out.failures.extend(check_string_array(steps, "rollback_disposition.steps", false));
        }
    }

    if let Some(metrics) = require_object(object.get("metrics"), "metrics", ALLOWED_METRIC_FIELDS, &mut out.failures) {
        if !metrics.contains_key("adoption_metric") && !metrics.contains_key("operational_metrics") {
            out.failures.push("missing_metrics_content: metrics must define adoption_metric or operational_metrics".into());
        }
        if metrics.get("adoption_metric").is_some_and(|v| !v.is_string()) {
            out.failures.push("invalid_metrics.adoption_metric: must be a string".into());
        }
        if let Some(op) = metrics.get("operational_metrics") {
            out.failures.extend(check_string_array(op, "metrics.operational_metrics", true));
            if let Some(entries) = op.as_array() {
                out.operational_metrics.extend(entries.iter().filter_map(|e| e.as_str().map(ToString::to_string)));
            }
        }
    }

    if let Some(commands) = require_object(object.get("commands"), "commands", ALLOWED_COMMAND_FIELDS, &mut out.failures) {
        if let Some(val) = commands.get("allowlist") {
            match val.as_array() {
                Some(list) => {
                    for (idx, cmd) in list.iter().enumerate() {
                        match cmd.as_str() {
                            Some(s) => out.failures.extend(check_command_safety(s, &format!("commands.allowlist[{idx}]"))),
                            None => out.failures.push(format!("invalid_commands.allowlist[{idx}]: entry must be a string")),
                        }
                    }
                }
                None => out.failures.push("invalid_commands.allowlist: must be an array".into()),
            }
        }
        if commands.get("commentary").is_some_and(|v| !v.is_string()) {
            out.failures.push("invalid_commands.commentary: must be a string".into());
        }
    }

    if let Some(migrations) = require_object(object.get("migrations"), "migrations", ALLOWED_MIGRATION_FIELDS, &mut out.failures) {
        if let Some(na) = migrations.get("not_applicable") {
            if !na.is_boolean() {
                out.failures.push("invalid_migrations.not_applicable: must be a boolean".into());
            }
            if na.as_bool() == Some(true)
                && !migrations.get("justification").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty())
            {
                out.failures.push("missing_migrations.justification: migrations.not_applicable=true requires justification".into());
            }
        }
        for field in ["justification", "description"] {
            if migrations.get(field).is_some_and(|v| !v.is_string()) {
                out.failures.push(format!("invalid_migrations.{field}: must be a string"));
            }
        }
    }

    if let Some(rf) = object.get("readback_fixture").and_then(|v| v.as_str()) {
        if let Err(f) = check_repo_path(rf, "readback_fixture", workspace_root, FIXTURE_ROOT, true) {
            out.failures.extend(f);
        }
    }
    if let Some(neg_val) = object.get("negative_fixtures") {
        match neg_val.as_object() {
            Some(neg) => {
                for (k, v) in neg {
                    match v.as_str() {
                        Some(p) => {
                            if let Err(f) = check_repo_path(p, &format!("negative_fixtures.{k}"), workspace_root, FIXTURE_ROOT, true) {
                                out.failures.extend(f);
                            }
                        }
                        None => out.failures.push(format!("invalid_negative_fixtures.{k}: value must be a string path")),
                    }
                }
            }
            None => out.failures.push("invalid_negative_fixtures: negative_fixtures must be an object".into()),
        }
    }

    if let Some(cutover) = require_object(object.get("cutover_policy"), "cutover_policy", ALLOWED_CUTOVER_FIELDS, &mut out.failures) {
        for field in ["revision", "applicable_to"] {
            if !cutover.get(field).and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()) {
                out.failures.push(format!("missing_cutover_policy.{field}: must be a non-empty string"));
            }
        }
        out.cutover_policy_revision = cutover.get("revision").and_then(|v| v.as_str()).map(ToString::to_string);
        out.cutover_applicable_to = cutover.get("applicable_to").and_then(|v| v.as_str()).map(ToString::to_string);
        if let Some(mode) = cutover.get("enforcement_mode_at_cutover").and_then(|v| v.as_str()) {
            match parse_enforcement_mode(mode) {
                Some(parsed) => out.cutover_enforcement_mode = Some(parsed),
                None => out.failures.push(format!("invalid_cutover_policy.enforcement_mode_at_cutover: {mode:?} not in {ALLOWED_ENFORCEMENT_MODES:?}")),
            }
        }
        if let Some(gf) = cutover.get("grandfathered_rendering").and_then(|v| v.as_str()) {
            if gf != "not_applicable" {
                out.failures.push("invalid_cutover_policy.grandfathered_rendering: must be 'not_applicable'".into());
            } else {
                out.cutover_grandfathered_rendering = Some(gf.to_string());
            }
        }
        if let Some(eff) = cutover.get("effective_timestamp_iso8601") {
            match eff.as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()) {
                Some(dt) => out.cutover_effective_at = Some(dt.with_timezone(&Utc)),
                None => out.failures.push("invalid_cutover_policy.effective_timestamp_iso8601: must be an ISO-8601 timestamp string".into()),
            }
        }
    }

    for field in ["operator_message", "not_applicable_justification"] {
        if let Some(v) = object.get(field).and_then(|v| v.as_str()) {
            out.failures.extend(check_control_chars(v, field));
        }
    }
    out
}

fn require_object<'a>(
    val: Option<&'a serde_json::Value>,
    context: &str,
    allowed: &[&str],
    failures: &mut Vec<String>,
) -> Option<&'a serde_json::Map<String, serde_json::Value>> {
    match val {
        Some(v) => match v.as_object() {
            Some(obj) => {
                failures.extend(check_unknown_fields(obj, allowed, context));
                Some(obj)
            }
            None => {
                failures.push(format!("invalid_{context}: {context} must be an object"));
                None
            }
        },
        None => None,
    }
}

fn check_path_safety(value: &str, context: &str) -> Vec<String> {
    if value.starts_with('/') {
        return vec![format!("unsafe_path: absolute path in {context}: {value:?}")];
    }
    if Path::new(value).components().any(|c| matches!(c, Component::ParentDir)) {
        return vec![format!("unsafe_path: parent traversal (..) in {context}: {value:?}")];
    }
    Vec::new()
}

fn missing_rollout_fixture_path_is_materializable(value: &str, workspace_root: &str) -> bool {
    if !check_path_safety(value, "rollout_contract_fixture_placeholder").is_empty() {
        return false;
    }
    let relative = Path::new(value);
    if !relative.starts_with("docs/evidence/rollout-contract") {
        return false;
    }
    let workspace = Path::new(workspace_root);
    let Ok(canonical_allowed_root) = workspace.join("docs/evidence/rollout-contract").canonicalize() else {
        return false;
    };
    let target = workspace.join(relative);
    let mut ancestor = target.parent();
    while let Some(parent) = ancestor {
        if parent.exists() {
            return parent.canonicalize().is_ok_and(|c| c.starts_with(&canonical_allowed_root));
        }
        ancestor = parent.parent();
    }
    false
}

fn placeholder_lane_fields(source_lane: &str, next_step: &str, camel: bool) -> serde_json::Map<String, serde_json::Value> {
    let entries: &[(&str, &str, serde_json::Value)] = &[
        ("rollout_contract_status", "rolloutContractStatus", serde_json::json!("fail")),
        ("rollout_contract_decision", "rolloutContractDecision", serde_json::json!("hold")),
        ("rollout_contract_failure_reasons", "rolloutContractFailureReasons", serde_json::json!(["placeholder_pending_implementation_evidence"])),
        ("rollout_contract_waiver_state", "rolloutContractWaiverState", serde_json::json!("none")),
        ("rollout_contract_waiver_expires_at", "rolloutContractWaiverExpiresAt", serde_json::Value::Null),
        ("rollout_contract_enforcement_mode", "rolloutContractEnforcementMode", serde_json::json!("enforce")),
        ("rollout_contract_enforcement_mode_reason", "rolloutContractEnforcementModeReason", serde_json::json!("declared_fixture_placeholder")),
        ("rollout_contract_hold_conditions", "rolloutContractHoldConditions", serde_json::json!(["Replace engine materialized placeholder with proposal-specific rollout evidence."])),
        ("rollout_contract_rollback_disposition", "rolloutContractRollbackDisposition", serde_json::json!({
            "mode": "not_applicable",
            if camel { "dataLossRisk" } else { "data_loss_risk" }: "none"
        })),
        ("rollout_contract_source_lane", "rolloutContractSourceLane", serde_json::json!(source_lane)),
        ("rollout_contract_enabled_state", "rolloutContractEnabledState", serde_json::json!("disabled")),
        ("rollout_contract_disabled_reason_code", "rolloutContractDisabledReasonCode", serde_json::json!("placeholder_pending_implementation_evidence")),
        ("rollout_contract_action_id", "rolloutContractActionId", serde_json::Value::Null),
        ("rollout_contract_operator_message", "rolloutContractOperatorMessage", serde_json::json!("Rollout fixture placeholder created so implementation can start; this is not release evidence.")),
        ("rollout_contract_projection_integrity", "rolloutContractProjectionIntegrity", serde_json::json!("stale")),
        ("rollout_contract_cutover_policy_revision", "rolloutContractCutoverPolicyRevision", serde_json::Value::Null),
        ("rollout_contract_diagnostic_redaction", "rolloutContractDiagnosticRedaction", serde_json::json!("none")),
        ("rollout_contract_next_steps", "rolloutContractNextSteps", serde_json::json!([next_step])),
    ];
    entries.iter().map(|(s, c, v)| ((if camel { *c } else { *s }).to_string(), v.clone())).collect()
}

fn rollout_readback_placeholder(proposal: &serde_json::Value, relative_path: &str) -> serde_json::Value {
    let rev = proposal.get("proposal_revision_id").and_then(|v| v.as_str()).unwrap_or(DEFAULT_PROPOSAL_REVISION_ID);
    let pid = proposal
        .get("title")
        .and_then(|v| v.as_str())
        .and_then(|t| t.split_whitespace().find(|p| p.starts_with('P') && p[1..].chars().all(|c| c.is_ascii_digit())))
        .unwrap_or(DEFAULT_PROPOSAL_ID);
    let mut map = serde_json::Map::new();
    map.insert("schema_version".into(), serde_json::json!("operator_readback_v1"));
    map.insert("fixture_purpose".into(), serde_json::json!("Engine materialized placeholder for a rollout_contract_v1 readback fixture declared by an approved proposal. Implementation must replace or update this fixture with concrete evidence before the proposal gate can be treated as release evidence."));
    map.insert("proposal_id".into(), serde_json::json!(pid));
    map.insert("proposal_revision_id".into(), serde_json::json!(rev));
    map.insert("source_lane".into(), serde_json::json!("run_report"));
    map.insert("placeholder".into(), serde_json::json!({
        "materialized_by": "chainworks_engine", "path": relative_path, "status": "pending_implementation_evidence"
    }));
    map.extend(placeholder_lane_fields("run_report", "Replace placeholder with concrete operator readback evidence.", false));
    map.insert("parity_lanes".into(), serde_json::json!({
        "mcp": serde_json::Value::Object(placeholder_lane_fields("mcp", "Replace placeholder with concrete MCP readback evidence.", false)),
        "release_receipt": serde_json::Value::Object(placeholder_lane_fields("release_receipt", "Replace placeholder with concrete release receipt evidence.", false)),
        "graphql": serde_json::Value::Object(placeholder_lane_fields("graphql", "Replace placeholder with concrete GraphQL readback evidence.", true)),
    }));
    serde_json::Value::Object(map)
}

fn rollout_negative_fixture_placeholder(proposal: &serde_json::Value, fixture_kind: &str) -> serde_json::Value {
    let gate_aliases = proposal
        .get("rollout_contract_v1")
        .or_else(|| proposal.get("inline_rollout_contract_v1"))
        .and_then(|c| c.get("gate_aliases"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!(["proposal-placeholder"]));
    serde_json::json!({
        "schema_version": ROLLOUT_CONTRACT_SCHEMA_VERSION,
        "applicability": "required",
        "gate_aliases": gate_aliases,
        "commands": { "allowlist": [] },
        "migrations": {
            "not_applicable": true,
            "justification": "Engine materialized negative fixture placeholder; implementation must replace it with proposal-specific failing input."
        },
        "metrics": { "adoption_metric": "placeholder_negative_fixture_must_be_replaced" },
        "readback_lanes": ["run_report"],
        "readback_fields": ["rollout_contract_status"],
        "operator_report_fields": ["rollout_contract_status"],
        "hold_conditions": ["placeholder negative fixture"],
        "rollback_disposition": { "mode": "not_applicable", "data_loss_risk": "none" },
        "decision_vocabulary": ["pass", "fail"],
        "placeholder_fixture_kind": fixture_kind
    })
}

fn check_repo_path(
    value: &str,
    context: &str,
    workspace_root: &str,
    allowed_roots: &[&str],
    require_exists_prefix: bool,
) -> std::result::Result<PathBuf, Vec<String>> {
    let failures = check_path_safety(value, context);
    if !failures.is_empty() {
        return Err(failures);
    }
    let rel = Path::new(value);
    if !allowed_roots.iter().any(|r| rel.starts_with(r)) {
        return Err(vec![format!("unsafe_path: {context} must be under one of {allowed_roots:?}: {value:?}")]);
    }
    let candidate = Path::new(workspace_root).join(rel);
    if require_exists_prefix && !candidate.exists() {
        return Err(vec![format!("missing_fixture_path: {context} does not exist under workspace root: {value:?}")]);
    }
    canonical_repo_path(value, context, workspace_root, allowed_roots)
}

pub const REVIEW_STORAGE_READBACK_FIELDS: &[&str] = &[
    "storage_backend",
    "route_epoch",
    "route_admission_state",
    "accepted_run_generation",
    "accepted_receipt_id",
    "new_postgresql_admission_enabled",
    "history_search_admission_enabled",
    "native_behavioral_gate_status",
    "placement_trial_status",
    "search_coverage",
    "search_position",
    "search_snapshot_expires_at",
    "search_policy_revision",
    "recovery_point_id",
    "recovery_gap",
];

pub fn review_storage_readback_camel_key(snake: &str) -> &str {
    match snake {
        "storage_backend" => "storageBackend",
        "route_epoch" => "routeEpoch",
        "route_admission_state" => "routeAdmissionState",
        "accepted_run_generation" => "acceptedRunGeneration",
        "accepted_receipt_id" => "acceptedReceiptId",
        "new_postgresql_admission_enabled" => "newPostgresqlAdmissionEnabled",
        "history_search_admission_enabled" => "historySearchAdmissionEnabled",
        "native_behavioral_gate_status" => "nativeBehavioralGateStatus",
        "placement_trial_status" => "placementTrialStatus",
        "search_coverage" => "searchCoverage",
        "search_position" => "searchPosition",
        "search_snapshot_expires_at" => "searchSnapshotExpiresAt",
        "search_policy_revision" => "searchPolicyRevision",
        "recovery_point_id" => "recoveryPointId",
        "recovery_gap" => "recoveryGap",
        other => other,
    }
}

pub fn is_review_storage_rollout_contract(check: &StoredRolloutContractCheck) -> bool {
    check.proposal_id == "review-storage"
        || check.proposal_id == "proposal-115"
        || check.cutover_policy_revision.as_deref() == Some("review-storage-placement-v1")
}

pub async fn review_storage_rollout_readback_fields(
    pool: &SqlitePool,
    run_id: domain::ids::RunId,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let run_id_str = run_id.to_string();
    let route = db::review_storage::route(pool, run_id).await?;
    let route_admission_state = match route.state.as_str() {
        "active" => "open",
        other => other,
    };

    let acceptance: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT generation, candidate_id, receipt_json FROM review_storage_acceptances WHERE run_id = ?1 ORDER BY generation DESC LIMIT 1",
    )
    .bind(&run_id_str)
    .fetch_optional(pool)
    .await?;

    let (accepted_run_generation, accepted_receipt_id) = match acceptance {
        Some((generation, candidate_id, receipt_json)) => {
            let receipt_id = serde_json::from_str::<serde_json::Value>(&receipt_json)
                .ok()
                .and_then(|v| {
                    v.get("receipt_id")
                        .or_else(|| v.get("id"))
                        .and_then(|id| id.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or(candidate_id);
            (
                serde_json::Value::from(generation),
                serde_json::Value::String(receipt_id),
            )
        }
        None => {
            let generation: Option<i64> = sqlx::query_scalar(
                "SELECT MAX(generation) FROM workflow_output_generations WHERE run_id = ?1",
            )
            .bind(&run_id_str)
            .fetch_one(pool)
            .await?;
            (
                generation
                    .map(serde_json::Value::from)
                    .unwrap_or(serde_json::Value::Null),
                serde_json::Value::Null,
            )
        }
    };

    let admission = crate::review_storage_activation::readback(pool).await?;
    let new_postgresql_admission_enabled = admission["new_postgresql_admission_enabled"]
        .as_bool()
        .unwrap_or(false);
    let history_search_admission_enabled = admission["history_search_admission_enabled"]
        .as_bool()
        .unwrap_or(false);
    let native_behavioral_gate_status = admission["native_behavioral_gate_status"]
        .as_str()
        .unwrap_or("not_run")
        .to_owned();
    let placement_trial_status = admission["placement_trial_status"]
        .as_str()
        .unwrap_or("not_run")
        .to_owned();

    let now_ms = Utc::now().timestamp_millis();
    let snapshot: Option<(i64, String)> = sqlx::query_as(
        "SELECT expires_at_ms, payload_json FROM review_storage_search_snapshots WHERE json_extract(recipient_json, '$.run_id') = ?1 AND expires_at_ms > ?2 AND policy_version = COALESCE((SELECT version FROM review_source_access_policies WHERE run_id = ?1), 0) ORDER BY expires_at_ms DESC, rowid DESC LIMIT 1",
    )
    .bind(&run_id_str)
    .bind(now_ms)
    .fetch_optional(pool)
    .await?;

    let (search_coverage, search_position, search_snapshot_expires_at) = match snapshot {
        Some((expires_at_ms, payload_json)) => {
            let payload: serde_json::Value =
                serde_json::from_str(&payload_json).unwrap_or(serde_json::Value::Null);
            let expires_iso = DateTime::<Utc>::from_timestamp_millis(expires_at_ms)
                .map(|dt| serde_json::Value::String(dt.to_rfc3339()))
                .unwrap_or(serde_json::Value::Null);
            (
                payload
                    .get("coverage")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
                payload
                    .get("position")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
                expires_iso,
            )
        }
        None => (
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
        ),
    };

    let search_policy_revision: Option<i64> = sqlx::query_scalar(
        "SELECT version FROM review_source_access_policies WHERE run_id = ?1",
    )
    .bind(&run_id_str)
    .fetch_optional(pool)
    .await?;

    let recovery_point_id: Option<String> = sqlx::query_scalar(
        "SELECT backup_id FROM review_storage_last_verified_backup WHERE singleton = 1",
    )
    .fetch_optional(pool)
    .await?;

    let recovery_gap: Option<(i64, String)> = sqlx::query_as(
        "SELECT generation, reason FROM review_storage_restore_gaps WHERE run_id = ?1 ORDER BY generation DESC LIMIT 1",
    )
    .bind(&run_id_str)
    .fetch_optional(pool)
    .await?;

    let mut fields = serde_json::Map::new();
    fields.insert(
        "storage_backend".to_string(),
        serde_json::Value::String(route.backend),
    );
    fields.insert(
        "route_epoch".to_string(),
        serde_json::Value::from(route.epoch),
    );
    fields.insert(
        "route_admission_state".to_string(),
        serde_json::Value::String(route_admission_state.to_string()),
    );
    fields.insert("accepted_run_generation".to_string(), accepted_run_generation);
    fields.insert("accepted_receipt_id".to_string(), accepted_receipt_id);
    fields.insert(
        "new_postgresql_admission_enabled".to_string(),
        serde_json::Value::Bool(new_postgresql_admission_enabled),
    );
    fields.insert(
        "history_search_admission_enabled".to_string(),
        serde_json::Value::Bool(history_search_admission_enabled),
    );
    fields.insert(
        "native_behavioral_gate_status".to_string(),
        serde_json::Value::String(native_behavioral_gate_status),
    );
    fields.insert(
        "placement_trial_status".to_string(),
        serde_json::Value::String(placement_trial_status),
    );
    fields.insert("search_coverage".to_string(), search_coverage);
    fields.insert("search_position".to_string(), search_position);
    fields.insert(
        "search_snapshot_expires_at".to_string(),
        search_snapshot_expires_at,
    );
    fields.insert(
        "search_policy_revision".to_string(),
        search_policy_revision
            .map(serde_json::Value::from)
            .unwrap_or(serde_json::Value::Null),
    );
    fields.insert(
        "recovery_point_id".to_string(),
        recovery_point_id
            .map(serde_json::Value::String)
            .unwrap_or(serde_json::Value::Null),
    );
    fields.insert(
        "recovery_gap".to_string(),
        recovery_gap
            .map(|(generation, reason)| {
                serde_json::json!({
                    "generation": generation,
                    "reason": reason,
                })
            })
            .unwrap_or(serde_json::Value::Null),
    );
    Ok(fields)
}

pub async fn rollout_contract_readback_for_lane(
    pool: &SqlitePool,
    run_id: domain::ids::RunId,
    check: &StoredRolloutContractCheck,
    source_lane: &str,
) -> Result<serde_json::Value> {
    let mut readback = check.operator_readback_json_for_lane(source_lane);
    if is_review_storage_rollout_contract(check) {
        let fields = review_storage_rollout_readback_fields(pool, run_id).await?;
        if let Some(object) = readback.as_object_mut() {
            for (key, value) in fields {
                let target_key = if source_lane == "graphql" {
                    review_storage_readback_camel_key(&key).to_string()
                } else {
                    key
                };
                object.insert(target_key, value);
            }
        }
    }
    Ok(readback)
}

fn canonical_repo_path(
    value: &str,
    context: &str,
    workspace_root: &str,
    allowed_roots: &[&str],
) -> std::result::Result<PathBuf, Vec<String>> {
    let failures = check_path_safety(value, context);
    if !failures.is_empty() {
        return Err(failures);
    }
    let relative = Path::new(value);
    if !allowed_roots.iter().any(|root| relative.starts_with(root)) {
        return Err(vec![format!("unsafe_path: {context} must be under one of {allowed_roots:?}: {value:?}")]);
    }
    let workspace = Path::new(workspace_root);
    let canonical_candidate = workspace.join(relative).canonicalize().map_err(|e| {
        vec![format!("unsafe_path: {context} could not be canonicalized: {value:?}: {e}")]
    })?;
    let mut allowed = Vec::new();
    for root in allowed_roots {
        if !relative.starts_with(root) {
            continue;
        }
        match workspace.join(root).canonicalize() {
            Ok(c) => allowed.push(c),
            Err(e) => return Err(vec![format!("unsafe_path: allowed root {root:?} could not be canonicalized for {context}: {e}")]),
        }
    }
    if allowed.iter().any(|r| canonical_candidate.starts_with(r)) {
        Ok(canonical_candidate)
    } else {
        Err(vec![format!("unsafe_path: symlink escape or disallowed canonical target in {context}: {value:?}")])
    }
}

fn check_unknown_fields(object: &serde_json::Map<String, serde_json::Value>, allowed: &[&str], context: &str) -> Vec<String> {
    object
        .keys()
        .filter(|k| !allowed.contains(&k.as_str()))
        .map(|k| format!("unknown_field: {context}.{k} is not allowed"))
        .collect()
}

fn check_string_array(value: &serde_json::Value, context: &str, non_empty: bool) -> Vec<String> {
    let Some(entries) = value.as_array() else {
        return vec![format!("invalid_{context}: must be an array")];
    };
    let mut failures = Vec::new();
    if non_empty && entries.is_empty() {
        failures.push(format!("empty_{context}: {context} must have at least one entry when applicability=required"));
    }
    for (idx, entry) in entries.iter().enumerate() {
        match entry.as_str() {
            Some(s) => failures.extend(check_control_chars(s, &format!("{context}[{idx}]"))),
            None => failures.push(format!("invalid_{context}[{idx}]: entry must be a string")),
        }
    }
    failures
}

fn check_string_array_or_string_map(value: &serde_json::Value, context: &str) -> Vec<String> {
    if value.is_array() {
        return check_string_array(value, context, false);
    }
    let Some(entries) = value.as_object() else {
        return vec![format!("invalid_{context}: must be an array or object")];
    };
    let mut failures = Vec::new();
    for (k, v) in entries {
        failures.extend(check_control_chars(k, &format!("{context}.{k}")));
        match v.as_str() {
            Some(s) => failures.extend(check_control_chars(s, &format!("{context}.{k}"))),
            None => failures.push(format!("invalid_{context}.{k}: value must be a string")),
        }
    }
    failures
}

fn check_command_safety(cmd: &str, context: &str) -> Vec<String> {
    const METACHARS: &[char] = &['|', '&', ';', '$', '`', '>', '<', '(', ')', '{', '}'];
    let ctrl = check_control_chars(cmd, context);
    if !ctrl.is_empty() {
        return ctrl;
    }
    if let Some(ch) = METACHARS.iter().find(|c| cmd.contains(**c)) {
        return vec![format!("unsafe_command: shell metacharacter {ch:?} in {context}: {cmd:?}")];
    }
    if cmd.starts_with('/') {
        return vec![format!("unsafe_command: absolute path in {context}: {cmd:?}")];
    }
    if !cmd.starts_with("./scripts/") {
        return vec![format!("unsafe_command: command must start with './scripts/' in {context}: {cmd:?}")];
    }
    Vec::new()
}

fn check_control_chars(value: &str, context: &str) -> Vec<String> {
    for ch in value.chars() {
        let cp = ch as u32;
        if cp < 0x20 && !matches!(ch, '\t' | '\n' | '\r') {
            return vec![format!("control_characters: control character U+{cp:04X} in {context}")];
        }
    }
    Vec::new()
}

fn check_secret_like_values(value: &serde_json::Value, context: &str) -> Vec<String> {
    const MAX_JSON_DEPTH: usize = 64;
    const MAX_JSON_NODES: usize = 10_000;
    let mut failures = Vec::new();
    let mut stack = vec![(value, context.to_string(), 0usize)];
    let mut nodes = 0usize;
    while let Some((val, ctx, depth)) = stack.pop() {
        nodes += 1;
        if nodes > MAX_JSON_NODES {
            failures.push(format!("json_too_large: {ctx} exceeds {MAX_JSON_NODES} JSON nodes"));
            break;
        }
        if depth > MAX_JSON_DEPTH {
            failures.push(format!("json_too_deep: {ctx} exceeds {MAX_JSON_DEPTH} levels"));
            continue;
        }
        match val {
            serde_json::Value::Object(obj) => {
                for (k, nested) in obj {
                    stack.push((nested, format!("{ctx}.{k}"), depth + 1));
                    let lowered = k.to_ascii_lowercase();
                    if ["password", "token", "api_key", "apikey", "secret"].iter().any(|m| lowered.contains(m)) {
                        failures.push(format!("secret_like_field: {ctx}.{k} is not allowed"));
                    }
                }
            }
            serde_json::Value::Array(arr) => {
                for (i, nested) in arr.iter().enumerate() {
                    stack.push((nested, format!("{ctx}[{i}]"), depth + 1));
                }
            }
            serde_json::Value::String(s) => {
                failures.extend(check_control_chars(s, &ctx));
                let lowered = s.to_ascii_lowercase();
                if ["password=", "token=", "api_key=", "apikey=", "secret="].iter().any(|m| lowered.contains(m)) {
                    failures.push(format!("secret_like_value: {ctx} contains a secret-like assignment"));
                }
            }
            _ => {}
        }
    }
    failures
}

#[derive(Clone, Debug)]
struct ProposalMetadata {
    proposal_id: String,
    proposal_revision_id: String,
    contract_object_hash: String,
    content_snapshot_id: String,
}

impl ProposalMetadata {
    fn unknown() -> Self {
        Self {
            proposal_id: DEFAULT_PROPOSAL_ID.into(),
            proposal_revision_id: DEFAULT_PROPOSAL_REVISION_ID.into(),
            contract_object_hash: DEFAULT_CONTRACT_OBJECT_HASH.into(),
            content_snapshot_id: DEFAULT_CONTENT_SNAPSHOT_ID.into(),
        }
    }
    fn unknown_for_artifact(artifact: &Artifact) -> Self {
        Self { content_snapshot_id: artifact.id.to_string(), ..Self::unknown() }
    }
}

async fn proposal_metadata_from_artifact(
    pool: &SqlitePool, run: &Run, artifact: Option<&Artifact>,
) -> Result<Option<ProposalMetadata>> {
    let Some(artifact) = artifact else { return Ok(None); };
    let path = match rollout_input_path(run, artifact) {
        Ok(path) => path,
        Err(_) => return Ok(Some(ProposalMetadata::unknown_for_artifact(artifact))),
    };
    if !artifact.file_path.starts_with("chainworks://") && !path.exists() {
        return Ok(None);
    }
    let data = match read_proposal_input(pool, run, artifact, &path).await {
        Ok(data) => data,
        Err(_) => return Ok(Some(ProposalMetadata::unknown_for_artifact(artifact))),
    };
    let value: serde_json::Value = serde_json::from_slice(&data).unwrap_or(serde_json::Value::Null);
    Ok(Some(proposal_metadata_from_value(artifact, &value)))
}

async fn current_contract_identity(
    pool: &SqlitePool,
    run: &Run,
    artifact: Option<&Artifact>,
) -> Result<Option<CurrentContractIdentity>> {
    let Some(artifact) = artifact else {
        return Ok(None);
    };
    let path = match rollout_input_path(run, artifact) {
        Ok(path) => path,
        Err(_) => return Ok(None),
    };
    if !artifact.file_path.starts_with("chainworks://") && !path.exists() {
        return Ok(None);
    }
    let data = match read_proposal_input(pool, run, artifact, &path).await {
        Ok(data) => data,
        Err(_) => return Ok(None),
    };
    contract_identity_from_data(run, artifact, &path, &data)
}

fn contract_identity_from_data(
    run: &Run,
    artifact: &Artifact,
    path: &Path,
    data: &[u8],
) -> Result<Option<CurrentContractIdentity>> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) else { return Ok(None) };
    let metadata = proposal_metadata_from_value(artifact, &value);
    let contract_object_hash = extract_rollout_contract_source(&value, path, &run.workspace_root)?
        .map(|s| hash_json_value(&s.contract))
        .unwrap_or_else(|| DEFAULT_CONTRACT_OBJECT_HASH.into());
    Ok(Some(CurrentContractIdentity {
        proposal_id: metadata.proposal_id,
        proposal_revision_id: metadata.proposal_revision_id,
        proposal_content_hash: proposal_content_hash(data),
        contract_object_hash,
        content_snapshot_id: artifact.id.to_string(),
    }))
}

/// Activated P039 metadata is outside the repository by design. Only the canonical
/// registered engine snapshot can supply bytes via the manifest-bound input reader.
async fn verified_p039_approved_proposal(
    pool: &SqlitePool,
    run: &Run,
    artifact: Option<&Artifact>,
) -> Result<Option<(PathBuf, Vec<u8>)>> {
    use crate::run_carry_forward::{inputs, read_manifest};
    let Some(op) = db::repos::run_continuations::links(pool, &run.id.to_string()).await?.incoming else {
        return Ok(None);
    };
    let Some(artifact) = artifact else { return Ok(None) };
    let canonical = db::repos::runs::find_by_id(pool, run.id).await?.context("artifact_provenance_invalid: successor missing")?;
    let manifest = read_manifest(&op).await?;
    anyhow::ensure!(
        canonical.workspace_root == run.workspace_root
            && canonical.artifact_root == run.artifact_root
            && canonical.worktree_root == run.worktree_root
            && canonical.chainworks_meta_root == run.chainworks_meta_root
            && Path::new(&canonical.artifact_root) == manifest.workspace.metadata_root,
        "artifact_provenance_invalid: approved proposal roots"
    );
    let inputs::OutputResolution::Output(output) =
        inputs::output_for_predicate(pool, &canonical, &manifest.target.plan, "approved_proposal").await?
    else {
        anyhow::bail!("artifact_provenance_invalid: approved snapshot missing");
    };
    anyhow::ensure!(
        output.origin == inputs::InputOrigin::ApprovalSnapshot && output.artifact_id == Some(artifact.id),
        "artifact_provenance_invalid: approved snapshot authority"
    );
    let stored = db::repos::artifacts::find_by_id(pool, artifact.id)
        .await?
        .context("artifact_provenance_invalid: approved snapshot registration")?;
    anyhow::ensure!(
        serde_json::to_value(&stored)? == serde_json::to_value(artifact)?
            && stored.run_id == run.id
            && output.content.len() as u64 <= MAX_ROLLOUT_CONTRACT_INPUT_BYTES,
        "artifact_provenance_invalid: approved snapshot metadata"
    );
    Ok(Some((PathBuf::from(output.display_path), output.content.into_bytes())))
}

fn proposal_metadata_from_value(artifact: &Artifact, value: &serde_json::Value) -> ProposalMetadata {
    let proposal_revision_id = value.get("proposal_revision_id").and_then(|v| v.as_str()).unwrap_or(DEFAULT_PROPOSAL_REVISION_ID).to_string();
    let proposal_id = value
        .get("source_proposal")
        .and_then(|v| v.as_str())
        .and_then(|p| {
            let num = Path::new(p).file_name()?.to_str()?.split('-').next()?;
            num.chars().all(|c| c.is_ascii_digit()).then(|| format!("proposal-{num}"))
        })
        .or_else(|| value.get("proposal_id").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(str::to_string))
        .unwrap_or_else(|| DEFAULT_PROPOSAL_ID.into());
    let contract_object_hash = value
        .get("rollout_contract_v1")
        .or_else(|| value.get("inline_rollout_contract_v1"))
        .or_else(|| value.get("p084_self_contract"))
        .map(hash_json_value)
        .unwrap_or_else(|| DEFAULT_CONTRACT_OBJECT_HASH.into());
    ProposalMetadata {
        proposal_id,
        proposal_revision_id,
        contract_object_hash,
        content_snapshot_id: artifact.id.to_string(),
    }
}

fn proposal_content_hash(data: &[u8]) -> String {
    format!("sha256:{:x}", sha2::Sha256::digest(data))
}

fn rollout_input_path(run: &Run, artifact: &Artifact) -> Result<std::path::PathBuf> {
    if artifact.file_path.starts_with("chainworks://") {
        // Only used as the logical source for inline validation. The object store
        // is private; the real bytes are obtained by the run-scoped API below.
        return Ok(std::path::PathBuf::from(&artifact.name));
    }
    safe_artifact_path(&artifact.file_path, &run.workspace_root)
}

async fn read_proposal_input(
    pool: &SqlitePool, run: &Run, artifact: &Artifact, path: &std::path::Path,
) -> std::io::Result<Vec<u8>> {
    if !artifact.file_path.starts_with("chainworks://") {
        if let Some((_, bytes)) = verified_p039_approved_proposal(pool, run, Some(artifact))
            .await.map_err(|error| std::io::Error::other(error.to_string()))? {
            return Ok(bytes);
        }
        return read_bounded_rollout_contract_input(path);
    }
    let record = crate::workflow_bundle::read_artifact_uri(pool, run.id, &artifact.file_path)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    if record.content.len() as u64 > MAX_ROLLOUT_CONTRACT_INPUT_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Forge proposal too large",
        ));
    }
    Ok(record.content.into_bytes())
}

fn safe_artifact_path(file_path: &str, workspace_root: &str) -> Result<PathBuf> {
    let relative = Path::new(file_path);
    if relative.is_absolute() {
        anyhow::bail!("artifact path must be relative to workspace root: {file_path}");
    }
    if relative.components().any(|c| matches!(c, Component::ParentDir)) {
        anyhow::bail!("artifact path must not contain parent traversal: {file_path}");
    }
    let workspace = Path::new(workspace_root);
    let candidate = workspace.join(relative);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let workspace = workspace.canonicalize().with_context(|| format!("canonicalize workspace root {workspace_root}"))?;
    let canonical = candidate.canonicalize().with_context(|| format!("canonicalize artifact path {}", candidate.display()))?;
    if !canonical.starts_with(&workspace) {
        anyhow::bail!("artifact path {} resolves outside workspace root {}", canonical.display(), workspace.display());
    }
    Ok(canonical)
}

fn read_bounded_rollout_contract_input(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    let oversized = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("rollout contract input {} exceeds {} bytes", path.display(), MAX_ROLLOUT_CONTRACT_INPUT_BYTES),
        )
    };
    if file.metadata()?.len() > MAX_ROLLOUT_CONTRACT_INPUT_BYTES {
        return Err(oversized());
    }
    let mut data = Vec::new();
    file.take(MAX_ROLLOUT_CONTRACT_INPUT_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_ROLLOUT_CONTRACT_INPUT_BYTES {
        return Err(oversized());
    }
    Ok(data)
}

fn hash_json_value(value: &serde_json::Value) -> String {
    format!("sha256:{:x}", sha2::Sha256::digest(&serde_json::to_vec(value).unwrap_or_default()))
}

fn default_rollback_disposition() -> serde_json::Value {
    serde_json::json!({ "mode": "not_applicable", "data_loss_risk": "none", "steps": [] })
}

fn write_rollout_contract_check_projection(run: &Run, check: &StoredRolloutContractCheck) -> Result<()> {
    if run.uses_versioned_outputs() { return Ok(()); }
    let path = rollout_contract_check_projection_path(run);
    let projection = rollout_contract_check_projection_value(check);
    if let Err(error) = atomic_write_json(&path, &projection)
        .with_context(|| format!("write rollout contract check projection {}", path.display()))
    {
        warn!(
            run_id = %run.id,
            rollout_contract_check_id = %check.id,
            projection_path = %path.display(),
            error = %error,
            "Rollout contract check projection write failed; preserving authoritative DB record"
        );
    }
    Ok(())
}

fn classify_existing_projection(run: &Run, check: &StoredRolloutContractCheck) -> Result<Option<ProjectionDrift>> {
    if run.uses_versioned_outputs() { return Ok(None); }
    let path = rollout_contract_check_projection_path(run);
    if !path.exists() {
        return Ok(None);
    }
    let data = std::fs::read(&path).with_context(|| format!("read rollout contract projection {}", path.display()))?;
    let projection: serde_json::Value = match serde_json::from_slice(&data) {
        Ok(v) => v,
        Err(err) => return Ok(Some(ProjectionDrift {
            status: RolloutContractStatus::TamperDetected,
            projection_integrity: ProjectionIntegrity::TamperDetected,
            failure_reason: "tamper_detected_projection_invalid_json".into(),
            diagnostics: vec![format!("rollout_contract_check projection invalid JSON at {}: {err}", path.display())],
        })),
    };
    let expected = rollout_contract_check_projection_value(check);
    let mut mismatches: Vec<String> = [
        "schema_version", "authoritative_record_id", "run_id", "proposal_id",
        "proposal_revision_id", "proposal_content_hash", "contract_object_hash",
        "content_snapshot_id", "checker_version", "status", "decision", "lifecycle_state",
        "enforcement_mode", "rollback_disposition", "projection_integrity",
        "cutover_policy_revision", "redaction_state", "retry_count", "timeouts",
    ]
    .into_iter()
    .filter(|f| projection.get(*f) != expected.get(*f))
    .map(str::to_string)
    .collect();
    if mismatches.is_empty() {
        return Ok(None);
    }
    mismatches.truncate(8);
    let stale = projection.get("authoritative_record_id").and_then(|v| v.as_str())
        != expected.get("authoritative_record_id").and_then(|v| v.as_str());
    let (status, projection_integrity, failure_reason, label) = if stale {
        (RolloutContractStatus::Stale, ProjectionIntegrity::Stale, "stale_rollout_contract_projection", "stale")
    } else {
        (RolloutContractStatus::TamperDetected, ProjectionIntegrity::TamperDetected, "tamper_detected_rollout_contract_projection", "tamper-suspect")
    };
    Ok(Some(ProjectionDrift {
        status,
        projection_integrity,
        failure_reason: failure_reason.into(),
        diagnostics: vec![format!(
            "rollout_contract_check projection {label} at {} mismatches={}",
            path.display(), mismatches.join(",")
        )],
    }))
}

fn rollout_contract_check_projection_path(run: &Run) -> PathBuf {
    let base = match run.chainworks_meta_root.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(meta) if Path::new(meta).is_absolute() => PathBuf::from(meta),
        Some(meta) => Path::new(&run.workspace_root).join(meta),
        None => PathBuf::from(&run.artifact_root),
    };
    base.join("readiness").join("rollout-contract-check.json")
}

fn rollout_contract_check_projection_value(check: &StoredRolloutContractCheck) -> serde_json::Value {
    serde_json::json!({
        "schema_version": "rollout_contract_check_v1",
        "authoritative_record_id": check.id.to_string(),
        "run_id": check.run_id.to_string(),
        "proposal_id": check.proposal_id,
        "proposal_revision_id": check.proposal_revision_id,
        "proposal_content_hash": check.proposal_content_hash,
        "contract_object_hash": check.contract_object_hash,
        "content_snapshot_id": check.content_snapshot_id,
        "checker_version": check.checker_version,
        "status": check.status,
        "decision": check.decision,
        "lifecycle_state": check.lifecycle_state,
        "enforcement_mode": check.enforcement_mode,
        "failure_reasons": check.failure_reasons,
        "diagnostics": check.diagnostics,
        "waiver": check.waiver,
        "rollback_disposition": check.rollback_disposition,
        "projection_integrity": check.projection_integrity,
        "cutover_policy_revision": check.cutover_policy_revision,
        "redaction_state": check.redaction_state,
        "retry_count": check.retry_count,
        "timeouts": {
            "preflight_timeout_seconds": check.preflight_timeout_seconds,
            "infrastructure_retry_max": PREFLIGHT_INFRA_RETRY_BACKOFF_MS.len(),
        },
        "created_at": check.created_at.to_rfc3339(),
        "updated_at": check.updated_at.to_rfc3339(),
    })
}

fn atomic_write_json(path: &Path, value: &serde_json::Value) -> Result<()> {
    let parent = path.parent().with_context(|| format!("projection path has no parent: {}", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("create projection directory {}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod projection directory {}", parent.display()))?;
    }
    let file_name = path.file_name().and_then(|n| n.to_str())
        .with_context(|| format!("projection path has invalid file name: {}", path.display()))?;
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));
    let data = serde_json::to_vec_pretty(value).context("serialize rollout contract projection")?;
    {
        let mut f = std::fs::OpenOptions::new().create_new(true).write(true).open(&tmp_path)
            .with_context(|| format!("create temp projection {}", tmp_path.display()))?;
        f.write_all(&data).with_context(|| format!("write temp projection {}", tmp_path.display()))?;
        f.write_all(b"\n").with_context(|| format!("finish temp projection {}", tmp_path.display()))?;
        f.sync_all().with_context(|| format!("fsync temp projection {}", tmp_path.display()))?;
    }
    std::fs::rename(&tmp_path, path)
        .with_context(|| format!("rename temp projection {} to {}", tmp_path.display(), path.display()))?;
    std::fs::File::open(parent)
        .with_context(|| format!("open projection directory {}", parent.display()))?
        .sync_all()
        .with_context(|| format!("fsync projection directory {}", parent.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests;
