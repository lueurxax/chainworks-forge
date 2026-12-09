use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

macro_rules! string_enum {
    ($(#[$meta:meta])* pub enum $Name:ident, $label:literal { $($Variant:ident => $str_val:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $Name { $($Variant),+ }

        impl std::fmt::Display for $Name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(match self { $(Self::$Variant => $str_val),+ })
            }
        }

        impl std::str::FromStr for $Name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($str_val => Ok(Self::$Variant),)+
                    other => Err(format!("unknown {}: {other:?}", $label)),
                }
            }
        }
    };
}

string_enum!(
    /// Status of a rollout contract check.
    pub enum RolloutContractStatus, "rollout contract status" {
        Pass => "pass", Fail => "fail", Waived => "waived", NotApplicable => "not_applicable",
        Timeout => "timeout", Cancelled => "cancelled", MissingContract => "missing_contract",
        TamperDetected => "tamper_detected", Stale => "stale",
    }
);
string_enum!(
    /// Scheduling decision derived from a rollout contract check.
    pub enum RolloutContractDecision, "rollout contract decision" {
        Release => "release", Hold => "hold", Waive => "waive", NotApplicable => "not_applicable",
    }
);
string_enum!(
    /// Lifecycle state of a rollout contract check record.
    pub enum RolloutContractLifecycleState, "rollout contract lifecycle state" {
        Running => "running", Terminal => "terminal", Partial => "partial",
    }
);
string_enum!(
    /// Enforcement mode for the rollout contract preflight.
    pub enum RolloutContractEnforcementMode, "rollout contract enforcement mode" {
        Enforce => "enforce", Permissive => "permissive", Disabled => "disabled",
    }
);
string_enum!(
    /// Projection integrity classification.
    pub enum ProjectionIntegrity, "projection integrity" {
        Valid => "valid", TamperDetected => "tamper_detected", Stale => "stale",
    }
);

fn validate_redaction_state(redaction_state: &str) -> Result<&str> {
    match redaction_state {
        "none" | "partial" | "full" => Ok(redaction_state),
        other => anyhow::bail!(
            "invalid rollout_contract_checks.redaction_state {other:?}; expected one of none, partial, full"
        ),
    }
}

/// A stored rollout contract check record.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredRolloutContractCheck {
    pub id: Uuid,
    pub run_id: Uuid,
    pub proposal_id: String,
    pub proposal_revision_id: String,
    pub proposal_content_hash: String,
    pub contract_object_hash: String,
    pub content_snapshot_id: String,
    pub checker_version: String,
    pub status: RolloutContractStatus,
    pub decision: RolloutContractDecision,
    pub lifecycle_state: RolloutContractLifecycleState,
    pub enforcement_mode: RolloutContractEnforcementMode,
    pub failure_reasons: Vec<String>,
    pub diagnostics: Vec<String>,
    pub waiver: Option<serde_json::Value>,
    pub rollback_disposition: serde_json::Value,
    pub projection_integrity: ProjectionIntegrity,
    pub cutover_policy_revision: Option<String>,
    pub redaction_state: String,
    pub retry_count: i64,
    pub preflight_timeout_seconds: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RolloutContractMetricEvent {
    pub event_id: String,
    pub run_id: String,
    pub rollout_contract_check_id: String,
    pub metric_name: String,
    pub labels_json: serde_json::Value,
    pub value: f64,
    pub unit: String,
    pub occurred_at: DateTime<Utc>,
}

/// SEC-P083-HIGH-001: strip rollback_disposition to the four schema-mandated fields
/// (schema_version, mode, data_loss_risk, steps) before any readback lane serialization.
fn project_rollback_disposition(stored: &serde_json::Value, camel_case: bool) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    out.insert("schema_version".into(), serde_json::json!("rollback_disposition_v1"));
    if let Some(obj) = stored.as_object() {
        for (src, dst) in [
            ("mode", "mode"),
            ("data_loss_risk", if camel_case { "dataLossRisk" } else { "data_loss_risk" }),
            ("steps", "steps"),
        ] {
            if let Some(v) = obj.get(src) {
                out.insert(dst.into(), v.clone());
            }
        }
    }
    serde_json::Value::Object(out)
}

const READBACK_CAMEL_MAP: &[(&str, &str)] = &[
    ("schema_version", "schemaVersion"),
    ("authoritative_record_id", "authoritativeRecordId"),
    ("run_id", "runId"),
    ("proposal_id", "proposalId"),
    ("proposal_revision_id", "proposalRevisionId"),
    ("backend_decision", "backendDecision"),
    ("failure_reasons", "failureReasons"),
    ("waiver_state", "waiverState"),
    ("waiver_expires_at", "waiverExpiresAt"),
    ("enforcement_mode", "enforcementMode"),
    ("enforcement_mode_reason", "enforcementModeReason"),
    ("hold_conditions", "holdConditions"),
    ("rollback_disposition", "rollbackDisposition"),
    ("enabled_state", "enabledState"),
    ("disabled_reason_code", "disabledReasonCode"),
    ("action_id", "actionId"),
    ("operator_message", "operatorMessage"),
    ("source_lane", "sourceLane"),
    ("projection_integrity", "projectionIntegrity"),
    ("cutover_policy_revision", "cutoverPolicyRevision"),
    ("diagnostic_redaction", "diagnosticRedaction"),
    ("next_steps", "nextSteps"),
    ("adoption_metric", "adoptionMetric"),
    ("updated_at", "updatedAt"),
];

impl StoredRolloutContractCheck {
    pub fn operator_readback_json(&self) -> serde_json::Value {
        self.operator_readback_json_for_lane("run_report")
    }

    pub fn operator_readback_json_for_lane(&self, source_lane: &str) -> serde_json::Value {
        let source_lane = match source_lane {
            "run_report" | "mcp" | "release_receipt" | "graphql" => source_lane,
            _ => "run_report",
        };
        let waiver_field = |k: &str| self.waiver.as_ref().and_then(|w| w.get(k));
        let waiver_state = waiver_field("state")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(if self.waiver.is_some() { "active" } else { "none" });
        let waiver_expires_at = waiver_field("expires_at").cloned().unwrap_or(serde_json::Value::Null);
        let enforcement_mode_reason = waiver_field("reason_code")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                self.diagnostics.iter().find_map(|d| {
                    d.strip_prefix("rollout_contract_enforcement_mode_reason=").map(str::to_string)
                })
            });
        let disabled = self.enforcement_mode == RolloutContractEnforcementMode::Disabled;
        let disabled_reason_code = if disabled {
            enforcement_mode_reason.as_deref().map(serde_json::Value::from).unwrap_or(serde_json::Value::Null)
        } else {
            serde_json::Value::Null
        };
        let hold_conditions = if self.decision == RolloutContractDecision::Hold {
            self.failure_reasons.clone()
        } else {
            Vec::new()
        };
        let (next_step, operator_message) = match self.decision {
            RolloutContractDecision::Release => (
                "continue_implementation_scheduling",
                "Rollout contract preflight passed; implementation scheduling may continue.",
            ),
            RolloutContractDecision::Waive => (
                "continue_under_audited_scheduling_time_waiver",
                "Rollout contract preflight was waived by an audited scheduling-time policy.",
            ),
            RolloutContractDecision::Hold => (
                "repair_rollout_contract_or_apply_privileged_waiver",
                "Rollout contract preflight held implementation scheduling.",
            ),
            RolloutContractDecision::NotApplicable => (
                "no_rollout_contract_action",
                "Rollout contract preflight is not applicable for this run.",
            ),
        };
        let safe_rollback = project_rollback_disposition(&self.rollback_disposition, false);
        let readback = serde_json::json!({
            "schema_version": "operator_readback_v1",
            "authoritative_record_id": self.id.to_string(),
            "run_id": self.run_id.to_string(),
            "proposal_id": self.proposal_id,
            "proposal_revision_id": self.proposal_revision_id,
            "status": self.status,
            "backend_decision": self.decision,
            "failure_reasons": self.failure_reasons,
            "waiver_state": waiver_state,
            "waiver_expires_at": waiver_expires_at,
            "waiver": self.waiver,
            "enforcement_mode": self.enforcement_mode,
            "enforcement_mode_reason": enforcement_mode_reason,
            "hold_conditions": hold_conditions,
            "rollback_disposition": safe_rollback,
            "enabled_state": if disabled { "disabled" } else { "enabled" },
            "disabled_reason_code": disabled_reason_code,
            "action_id": format!("rollout_contract_check:{}", self.id),
            "operator_message": operator_message,
            "source_lane": source_lane,
            "projection_integrity": self.projection_integrity,
            "cutover_policy_revision": self.cutover_policy_revision,
            "diagnostic_redaction": self.redaction_state,
            "next_steps": [next_step],
            "adoption_metric": self.adoption_metric_summary_json(),
            "updated_at": self.updated_at.to_rfc3339(),
            "rollout_contract_shutdown_deadline_config_state": "not_configured",
            "rollout_contract_command_lease_ttl_config_state": "not_configured",
            "p083_rollback_ttl_expires_at": serde_json::Value::Null,
            "p083_last_preflight_hash": serde_json::Value::Null,
        });
        if source_lane == "graphql" {
            camel_case_operator_readback_json(&readback, &self.rollback_disposition)
        } else {
            readback
        }
    }

    fn adoption_metric_summary_json(&self) -> serde_json::Value {
        let passed = matches!(
            (&self.status, &self.decision),
            (RolloutContractStatus::Pass, RolloutContractDecision::Release)
                | (RolloutContractStatus::Waived, RolloutContractDecision::Waive)
        );
        serde_json::json!({
            "name": "new_applicable_proposals_with_passing_rollout_contract_percent",
            "applicable_proposals": 1,
            "passing_rollout_contracts": i32::from(passed),
            "percent": if passed { 100.0 } else { 0.0 },
            "status": if passed { "pass" } else { "not_green" }
        })
    }
}

fn camel_case_operator_readback_json(
    value: &serde_json::Value,
    raw_rollback: &serde_json::Value,
) -> serde_json::Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, val) in object {
        let mapped = READBACK_CAMEL_MAP
            .iter()
            .find_map(|(src, dst)| (*src == key).then_some(*dst))
            .unwrap_or(key.as_str());
        let val = match key.as_str() {
            "rollback_disposition" => project_rollback_disposition(raw_rollback, true),
            "adoption_metric" => val
                .as_object()
                .map(|m| {
                    serde_json::Value::Object(
                        m.iter()
                            .map(|(k, v)| {
                                let k = match k.as_str() {
                                    "applicable_proposals" => "applicableProposals",
                                    "passing_rollout_contracts" => "passingRolloutContracts",
                                    other => other,
                                };
                                (k.to_string(), v.clone())
                            })
                            .collect(),
                    )
                })
                .unwrap_or_else(|| val.clone()),
            _ => val.clone(),
        };
        out.insert(mapped.to_string(), val);
    }
    serde_json::Value::Object(out)
}

/// Input for creating or upserting a rollout contract check.
#[derive(Clone, Debug)]
pub struct UpsertRolloutContractCheck {
    pub id: Uuid,
    pub run_id: Uuid,
    pub proposal_id: String,
    pub proposal_revision_id: String,
    pub proposal_content_hash: String,
    pub contract_object_hash: String,
    pub content_snapshot_id: String,
    pub checker_version: String,
    pub status: RolloutContractStatus,
    pub decision: RolloutContractDecision,
    pub lifecycle_state: RolloutContractLifecycleState,
    pub enforcement_mode: RolloutContractEnforcementMode,
    pub failure_reasons: Vec<String>,
    pub diagnostics: Vec<String>,
    pub waiver: Option<serde_json::Value>,
    pub rollback_disposition: serde_json::Value,
    pub projection_integrity: ProjectionIntegrity,
    pub cutover_policy_revision: Option<String>,
    pub redaction_state: String,
    pub retry_count: i64,
    pub preflight_timeout_seconds: i64,
}

pub async fn upsert_rollout_contract_check(
    pool: &SqlitePool,
    input: &UpsertRolloutContractCheck,
    now: DateTime<Utc>,
) -> Result<StoredRolloutContractCheck> {
    let redaction_state = validate_redaction_state(&input.redaction_state)?;
    let failure_reasons_json = serde_json::to_string(&input.failure_reasons).context("serialize failure_reasons")?;
    let diagnostics_json = serde_json::to_string(&input.diagnostics).context("serialize diagnostics")?;
    let waiver_json = input.waiver.as_ref().map(|w| serde_json::to_string(w).context("serialize waiver")).transpose()?;
    let rollback_json = serde_json::to_string(&input.rollback_disposition).context("serialize rollback_disposition")?;

    crate::execute_repository_write!(
        pool,
        "rollout_contract_checks.upsert_rollout_contract_check",
        sqlx::query(
            r#"INSERT INTO rollout_contract_checks (
              id, run_id, proposal_id, proposal_revision_id, proposal_content_hash,
              contract_object_hash, content_snapshot_id, checker_version, status, decision,
              lifecycle_state, enforcement_mode, failure_reasons_json, diagnostics_json,
              waiver_json, rollback_disposition_json, projection_integrity, cutover_policy_revision,
              redaction_state, retry_count, preflight_timeout_seconds, created_at, updated_at
            ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?22)
            ON CONFLICT(id) DO UPDATE SET
              status=excluded.status, decision=excluded.decision, lifecycle_state=excluded.lifecycle_state,
              enforcement_mode=excluded.enforcement_mode, failure_reasons_json=excluded.failure_reasons_json,
              diagnostics_json=excluded.diagnostics_json, waiver_json=excluded.waiver_json,
              rollback_disposition_json=excluded.rollback_disposition_json, projection_integrity=excluded.projection_integrity,
              cutover_policy_revision=excluded.cutover_policy_revision, redaction_state=excluded.redaction_state,
              retry_count=excluded.retry_count, updated_at=excluded.updated_at"#,
        )
        .bind(input.id.to_string()).bind(input.run_id.to_string())
        .bind(&input.proposal_id).bind(&input.proposal_revision_id)
        .bind(&input.proposal_content_hash).bind(&input.contract_object_hash)
        .bind(&input.content_snapshot_id).bind(&input.checker_version)
        .bind(input.status.to_string()).bind(input.decision.to_string())
        .bind(input.lifecycle_state.to_string()).bind(input.enforcement_mode.to_string())
        .bind(&failure_reasons_json).bind(&diagnostics_json)
        .bind(waiver_json.as_deref()).bind(&rollback_json)
        .bind(input.projection_integrity.to_string())
        .bind(input.cutover_policy_revision.as_deref())
        .bind(redaction_state).bind(input.retry_count).bind(input.preflight_timeout_seconds)
        .bind(now.to_rfc3339())
    )
    .context("upsert rollout_contract_checks")?;

    let stored = find_rollout_contract_check(pool, input.id)
        .await?
        .context("rollout contract check not found after upsert")?;
    record_rollout_contract_metric_events(pool, &stored, now).await?;
    Ok(stored)
}

pub async fn find_rollout_contract_check(
    pool: &SqlitePool,
    id: Uuid,
) -> Result<Option<StoredRolloutContractCheck>> {
    sqlx::query("SELECT * FROM rollout_contract_checks WHERE id = ?1")
        .bind(id.to_string())
        .fetch_optional(pool)
        .await
        .context("find rollout_contract_check")?
        .map(|r| parse_row(&r))
        .transpose()
}

pub async fn find_terminal_rollout_contract_check_for_run(
    pool: &SqlitePool,
    run_id: Uuid,
) -> Result<Option<StoredRolloutContractCheck>> {
    sqlx::query(
        "SELECT * FROM rollout_contract_checks WHERE run_id = ?1 AND lifecycle_state = 'terminal' ORDER BY updated_at DESC LIMIT 1",
    )
    .bind(run_id.to_string())
    .fetch_optional(pool)
    .await
    .context("find terminal rollout_contract_check for run")?
    .map(|r| parse_row(&r))
    .transpose()
}

pub async fn list_rollout_contract_metric_events_for_run(
    pool: &SqlitePool,
    run_id: Uuid,
) -> Result<Vec<RolloutContractMetricEvent>> {
    let rows = sqlx::query(
        "SELECT * FROM rollout_contract_metric_events WHERE run_id = ?1 ORDER BY occurred_at ASC, event_id ASC",
    )
    .bind(run_id.to_string())
    .fetch_all(pool)
    .await
    .context("list rollout contract metric events for run")?;
    rows.iter().map(parse_metric_event_row).collect()
}

async fn record_rollout_contract_metric_events(
    pool: &SqlitePool,
    check: &StoredRolloutContractCheck,
    occurred_at: DateTime<Utc>,
) -> Result<()> {
    if check.lifecycle_state != RolloutContractLifecycleState::Terminal {
        return Ok(());
    }
    let check_id = check.id.to_string();
    crate::execute_repository_write!(
        pool,
        "rollout_contract_checks.record_rollout_contract_metric_events",
        sqlx::query("DELETE FROM rollout_contract_metric_events WHERE rollout_contract_check_id = ?1")
            .bind(&check_id)
    )
    .context("delete stale rollout contract metric events")?;

    for event in metric_events_for_check(check, occurred_at) {
        crate::execute_repository_write!(
            pool,
            "rollout_contract_checks.record_rollout_contract_metric_events",
            sqlx::query(
                "INSERT INTO rollout_contract_metric_events (event_id, run_id, rollout_contract_check_id, metric_name, labels_json, value, unit, occurred_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            )
            .bind(&event.event_id)
            .bind(&event.run_id)
            .bind(&event.rollout_contract_check_id)
            .bind(&event.metric_name)
            .bind(serde_json::to_string(&event.labels_json)?)
            .bind(event.value)
            .bind(&event.unit)
            .bind(event.occurred_at.to_rfc3339())
        )
        .context("insert rollout contract metric event")?;
    }
    Ok(())
}

fn metric_events_for_check(
    check: &StoredRolloutContractCheck,
    occurred_at: DateTime<Utc>,
) -> Vec<RolloutContractMetricEvent> {
    let mut events = Vec::new();
    let status = check.status.to_string();
    let mode = check.enforcement_mode.to_string();
    let would_block = rollout_contract_check_would_block(check);
    let pid = &check.proposal_id;
    let push = |events: &mut Vec<_>, name: &str, labels: serde_json::Value| {
        events.push(RolloutContractMetricEvent {
            event_id: format!("rollout-contract:{}:{:03}", check.id, events.len()),
            run_id: check.run_id.to_string(),
            rollout_contract_check_id: check.id.to_string(),
            metric_name: name.to_string(),
            labels_json: labels,
            value: 1.0,
            unit: "count".to_string(),
            occurred_at,
        });
    };

    let reasons: Vec<&str> = if check.failure_reasons.is_empty() {
        vec!["none"]
    } else {
        check.failure_reasons.iter().map(String::as_str).collect()
    };
    for reason in reasons {
        push(&mut events, "rollout_contract_lint_total", serde_json::json!({
            "proposal_id": pid, "status": &status, "failure_reason": bounded_metric_label(reason),
        }));
    }
    push(&mut events, "rollout_contract_enforcement_mode_total", serde_json::json!({
        "proposal_id": pid, "mode": &mode,
    }));
    if check.enforcement_mode == RolloutContractEnforcementMode::Permissive {
        push(&mut events, "rollout_contract_permissive_dogfood_total", serde_json::json!({
            "proposal_id": pid, "status": &status, "would_block": would_block,
        }));
    }
    if check.enforcement_mode == RolloutContractEnforcementMode::Enforce && would_block {
        push(&mut events, "rollout_contract_run_start_block_total", serde_json::json!({
            "proposal_id": pid, "reason": bounded_metric_label(primary_failure_reason(check)), "enforcement_mode": "enforce",
        }));
    }
    if check.status == RolloutContractStatus::Waived {
        let w_field = |k: &str, d: &'static str| {
            check.waiver.as_ref().and_then(|w| w.get(k)).and_then(serde_json::Value::as_str).unwrap_or(d)
        };
        push(&mut events, "rollout_contract_waiver_total", serde_json::json!({
            "proposal_id": pid, "reason": bounded_metric_label(w_field("reason_code", "scheduling_time_waiver")),
            "waiver_state": w_field("state", "active"),
        }));
    }
    if check.status == RolloutContractStatus::Cancelled {
        push(&mut events, "rollout_contract_preflight_cancelled_total", serde_json::json!({
            "proposal_id": pid, "reason": bounded_metric_label(primary_failure_reason(check)),
        }));
    }
    if check.failure_reasons.iter().any(|r| r == "rollout_contract_preflight_retry_exhausted") {
        push(&mut events, "rollout_contract_retry_exhausted_total", serde_json::json!({
            "proposal_id": pid, "failure_class": "infrastructure",
        }));
    }
    if check.projection_integrity != ProjectionIntegrity::Valid {
        let integrity = check.projection_integrity.to_string();
        push(&mut events, "rollout_contract_tamper_or_stale_projection_total", serde_json::json!({
            "proposal_id": pid, "projection_integrity": &integrity,
        }));
        push(&mut events, "rollout_contract_hash_drift_total", serde_json::json!({
            "proposal_id": pid, "drift_class": &integrity,
        }));
    }
    if check.diagnostics.iter().any(|d| d.contains("partial") && d.contains("recovered")) {
        push(&mut events, "rollout_contract_partial_write_recovered_total", serde_json::json!({
            "proposal_id": pid, "recovery": "projection_rewrite",
        }));
    }
    for reason in &check.failure_reasons {
        let followup = [
            ("missing_metrics", "missing_metrics"),
            ("missing_readback", "missing_readback"),
            ("missing_gate", "missing_gate_alias"),
            ("missing_operator_report_fields", "missing_operator_report_fields"),
        ]
        .iter()
        .find_map(|(needle, label)| reason.contains(needle).then_some(*label));
        if let Some(followup_type) = followup {
            push(&mut events, "late_rollout_evidence_followup_total", serde_json::json!({
                "proposal_id": pid, "followup_type": bounded_metric_label(followup_type),
            }));
        }
    }
    events
}

fn rollout_contract_check_would_block(check: &StoredRolloutContractCheck) -> bool {
    let green = matches!(
        (&check.status, &check.decision),
        (RolloutContractStatus::Pass, RolloutContractDecision::Release)
            | (RolloutContractStatus::Waived, RolloutContractDecision::Waive)
            | (RolloutContractStatus::NotApplicable, RolloutContractDecision::NotApplicable)
    );
    !green && check.enforcement_mode != RolloutContractEnforcementMode::Disabled
}

fn primary_failure_reason(check: &StoredRolloutContractCheck) -> &str {
    check.failure_reasons.first().map(String::as_str).unwrap_or_else(|| match check.status {
        RolloutContractStatus::Pass => "none",
        RolloutContractStatus::Fail => "rollout_contract_fail",
        RolloutContractStatus::Waived => "scheduling_time_waiver",
        RolloutContractStatus::NotApplicable => "not_applicable",
        RolloutContractStatus::Timeout => "rollout_contract_preflight_timeout",
        RolloutContractStatus::Cancelled => "rollout_contract_preflight_cancelled",
        RolloutContractStatus::MissingContract => "missing_rollout_contract_check",
        RolloutContractStatus::TamperDetected => "tamper_detected_rollout_contract_projection",
        RolloutContractStatus::Stale => "stale_rollout_contract_projection",
    })
}

fn bounded_metric_label(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':') { ch } else { '_' })
        .take(96)
        .collect()
}

fn default_rollback_disposition_json() -> String {
    serde_json::json!({"mode": "not_applicable", "data_loss_risk": "none", "steps": []}).to_string()
}

include!(concat!(env!("OUT_DIR"), "/record-adapters/rollout_contract_checks.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;

    async fn test_pool() -> (TempDir, SqlitePool) {
        let dir = TempDir::new().unwrap();
        let url = format!("sqlite://{}?mode=rwc", dir.path().join("test.db").display());
        let pool = crate::pool::create_pool(&url).await.unwrap();
        let writer = Arc::new(crate::writer::DbWriter::new(pool.clone()));
        crate::writer::register_shared_writer(&pool, writer).await.unwrap();
        (dir, pool)
    }

    fn make_input(run_id: Uuid) -> UpsertRolloutContractCheck {
        UpsertRolloutContractCheck {
            id: Uuid::new_v4(),
            run_id,
            proposal_id: "proposal-084".into(),
            proposal_revision_id: "p084-r5".into(),
            proposal_content_hash: "sha256:abc".into(),
            contract_object_hash: "sha256:def".into(),
            content_snapshot_id: "snap-test".into(),
            checker_version: "1.0.0".into(),
            status: RolloutContractStatus::Pass,
            decision: RolloutContractDecision::Release,
            lifecycle_state: RolloutContractLifecycleState::Terminal,
            enforcement_mode: RolloutContractEnforcementMode::Enforce,
            failure_reasons: vec![],
            diagnostics: vec![],
            waiver: None,
            rollback_disposition: serde_json::json!({
                "mode": "feature_flag_disable_or_enforcement_mode_permissive",
                "data_loss_risk": "none",
                "steps": ["Move enforcement mode through an audited mutation."]
            }),
            projection_integrity: ProjectionIntegrity::Valid,
            cutover_policy_revision: Some("p084-cutover-v1".into()),
            redaction_state: "none".into(),
            retry_count: 0,
            preflight_timeout_seconds: 45,
        }
    }

    #[tokio::test]
    async fn upsert_and_find_roundtrip() {
        let (_dir, pool) = test_pool().await;
        let run_id = Uuid::new_v4();
        let input = make_input(run_id);
        let stored = upsert_rollout_contract_check(&pool, &input, Utc::now()).await.unwrap();
        assert_eq!(stored.id, input.id);
        assert_eq!(stored.run_id, run_id);
        assert_eq!(stored.status, RolloutContractStatus::Pass);
        assert_eq!(stored.decision, RolloutContractDecision::Release);
        assert_eq!(stored.lifecycle_state, RolloutContractLifecycleState::Terminal);
        assert_eq!(stored.enforcement_mode, RolloutContractEnforcementMode::Enforce);
        assert!(stored.failure_reasons.is_empty());
        assert_eq!(stored.cutover_policy_revision.as_deref(), Some("p084-cutover-v1"));

        let found = find_rollout_contract_check(&pool, input.id).await.unwrap().expect("should find by id");
        assert_eq!(found.id, input.id);
        assert_eq!(found.proposal_id, "proposal-084");
    }

    #[tokio::test]
    async fn find_terminal_for_run() {
        let (_dir, pool) = test_pool().await;
        let run_id = Uuid::new_v4();
        let now = Utc::now();
        let mut input = make_input(run_id);
        input.lifecycle_state = RolloutContractLifecycleState::Running;
        upsert_rollout_contract_check(&pool, &input, now).await.unwrap();
        assert!(find_terminal_rollout_contract_check_for_run(&pool, run_id).await.unwrap().is_none());

        upsert_rollout_contract_check(&pool, &make_input(run_id), now).await.unwrap();
        let found = find_terminal_rollout_contract_check_for_run(&pool, run_id)
            .await
            .unwrap()
            .expect("should find terminal record");
        assert_eq!(found.lifecycle_state, RolloutContractLifecycleState::Terminal);
    }

    #[tokio::test]
    async fn upsert_updates_status_on_conflict() {
        let (_dir, pool) = test_pool().await;
        let run_id = Uuid::new_v4();
        let now = Utc::now();
        let input = make_input(run_id);
        upsert_rollout_contract_check(&pool, &input, now).await.unwrap();

        let updated = upsert_rollout_contract_check(
            &pool,
            &UpsertRolloutContractCheck {
                id: input.id,
                status: RolloutContractStatus::Fail,
                decision: RolloutContractDecision::Hold,
                failure_reasons: vec!["missing_metrics".into()],
                ..make_input(run_id)
            },
            now,
        )
        .await
        .unwrap();
        assert_eq!(updated.status, RolloutContractStatus::Fail);
        assert_eq!(updated.decision, RolloutContractDecision::Hold);
        assert_eq!(updated.failure_reasons, vec!["missing_metrics"]);
    }

    #[tokio::test]
    async fn terminal_upsert_records_bounded_rollout_metric_events() {
        let (_dir, pool) = test_pool().await;
        let run_id = Uuid::new_v4();
        let now = Utc::now();
        let input = UpsertRolloutContractCheck {
            status: RolloutContractStatus::Fail,
            decision: RolloutContractDecision::Hold,
            failure_reasons: vec!["missing_metrics".into()],
            ..make_input(run_id)
        };
        let check_id = input.id.to_string();
        upsert_rollout_contract_check(&pool, &input, now).await.unwrap();

        let events = list_rollout_contract_metric_events_for_run(&pool, run_id).await.unwrap();
        assert!(events.iter().any(|e| e.metric_name == "rollout_contract_lint_total" && e.labels_json["failure_reason"] == "missing_metrics"));
        assert!(events.iter().any(|e| e.metric_name == "rollout_contract_enforcement_mode_total"));
        assert!(events.iter().any(|e| e.metric_name == "rollout_contract_run_start_block_total" && e.labels_json["reason"] == "missing_metrics"));
        assert!(events.iter().any(|e| e.metric_name == "late_rollout_evidence_followup_total"));

        upsert_rollout_contract_check(
            &pool,
            &UpsertRolloutContractCheck { id: input.id, ..make_input(run_id) },
            now,
        )
        .await
        .unwrap();
        let updated_events = list_rollout_contract_metric_events_for_run(&pool, run_id).await.unwrap();
        assert!(updated_events.iter().all(|e| e.rollout_contract_check_id == check_id));
        assert!(!updated_events.iter().any(|e| e.metric_name == "rollout_contract_run_start_block_total"));
    }

    #[tokio::test]
    async fn upsert_rejects_non_canonical_redaction_state() {
        let (_dir, pool) = test_pool().await;
        let mut input = make_input(Uuid::new_v4());
        input.redaction_state = "bounded".into();
        let error = upsert_rollout_contract_check(&pool, &input, Utc::now())
            .await
            .expect_err("non-canonical diagnostic redaction state must not persist");
        assert!(error.to_string().contains("redaction_state"), "error should name the invalid redaction_state: {error:#}");
    }

    #[test]
    fn operator_readback_json_exposes_required_decision_surface() {
        let mut check = make_input(Uuid::new_v4());
        check.status = RolloutContractStatus::Fail;
        check.decision = RolloutContractDecision::Hold;
        check.failure_reasons = vec!["missing_rollout_contract_check".into()];
        check.waiver = Some(serde_json::json!({
            "state": "active", "expires_at": "2026-05-03T00:00:00Z", "reason_code": "emergency_override"
        }));
        check.redaction_state = "partial".into();

        let stored = StoredRolloutContractCheck {
            id: check.id, run_id: check.run_id, proposal_id: check.proposal_id,
            proposal_revision_id: check.proposal_revision_id, proposal_content_hash: check.proposal_content_hash,
            contract_object_hash: check.contract_object_hash, content_snapshot_id: check.content_snapshot_id,
            checker_version: check.checker_version, status: check.status, decision: check.decision,
            lifecycle_state: check.lifecycle_state, enforcement_mode: check.enforcement_mode,
            failure_reasons: check.failure_reasons, diagnostics: check.diagnostics, waiver: check.waiver,
            rollback_disposition: check.rollback_disposition, projection_integrity: check.projection_integrity,
            cutover_policy_revision: check.cutover_policy_revision, redaction_state: check.redaction_state,
            retry_count: check.retry_count, preflight_timeout_seconds: check.preflight_timeout_seconds,
            created_at: Utc::now(), updated_at: Utc::now(),
        };

        let readback = stored.operator_readback_json();
        assert_eq!(readback["schema_version"], "operator_readback_v1");
        assert_eq!(readback["status"], "fail");
        assert_eq!(readback["backend_decision"], "hold");
        assert_eq!(readback["waiver_state"], "active");
        assert_eq!(readback["enforcement_mode_reason"], "emergency_override");
        assert_eq!(readback["hold_conditions"], serde_json::json!(["missing_rollout_contract_check"]));
        assert_eq!(readback["projection_integrity"], "valid");
        assert_eq!(readback["rollback_disposition"]["mode"], "feature_flag_disable_or_enforcement_mode_permissive");
        assert_eq!(readback["source_lane"], "run_report");
        assert_eq!(stored.operator_readback_json_for_lane("release_receipt")["source_lane"], "release_receipt");
        let graphql = stored.operator_readback_json_for_lane("graphql");
        assert_eq!(graphql["schemaVersion"], "operator_readback_v1");
        assert_eq!(graphql["backendDecision"], "hold");
        assert_eq!(graphql["sourceLane"], "graphql");
        assert_eq!(graphql["rollbackDisposition"]["dataLossRisk"], serde_json::json!("none"));
        assert_eq!(graphql["adoptionMetric"]["name"], "new_applicable_proposals_with_passing_rollout_contract_percent");
        assert_eq!(readback["adoption_metric"]["applicable_proposals"], 1);
        assert_eq!(readback["diagnostic_redaction"], "partial");
        assert!(readback["action_id"].as_str().unwrap().starts_with("rollout_contract_check:"));
    }
}

// ── P083 migration readback ─────────────────────────────────────────────────

/// Metadata for a single P083 migration in the operator readback lane.
#[derive(Debug, Serialize)]
pub struct P083MigrationReadbackRow {
    pub logical_id: String,
    pub filename: String,
    pub sha256: String,
    pub depends_on: Vec<String>,
    pub applied_at: Option<String>,
    pub schema_version: String,
    pub state: String,
    pub verification_query_result: String,
}

const P083_MIGRATIONS: &[(i64, &str, &str, &[&str], &str)] = &[
    (
        79,
        "p083_001_artifact_lineage_report_kind",
        "control-plane/crates/db/migrations/087_p083_001_artifact_lineage_report_kind.sql",
        &[],
        "SELECT artifact_id FROM artifact_lineage WHERE artifact_role = 'report' AND active = 1 AND (report_kind IS NULL OR report_kind NOT IN ('proposal_current','proposal_revision_summary','proposal_feedback_coverage','review_summary','run_report','release_receipt','evidence_pack'));",
    ),
    (
        80,
        "p083_002_command_idempotency_generations",
        "control-plane/crates/db/migrations/088_p083_002_command_idempotency_generations.sql",
        &["p083_001_artifact_lineage_report_kind"],
        "SELECT principal_id, request_id, lease_generation, COUNT(*) FROM command_idempotency GROUP BY principal_id, request_id, lease_generation HAVING COUNT(*) > 1;",
    ),
    (
        81,
        "p083_003_shutdown_receipts_and_signals",
        "control-plane/crates/db/migrations/089_p083_003_shutdown_receipts_and_signals.sql",
        &["p083_002_command_idempotency_generations"],
        "SELECT receipt_id FROM shutdown_interrupted_receipts WHERE (interrupted_state = 'queued_no_signal' AND queue_rank IS NULL) OR (interrupted_state <> 'queued_no_signal' AND queue_rank IS NOT NULL);",
    ),
    (
        82,
        "p083_004_cancel_late_output_overflow",
        "control-plane/crates/db/migrations/090_p083_004_cancel_late_output_overflow.sql",
        &["p083_003_shutdown_receipts_and_signals"],
        "SELECT scope, normalized_run_id, normalized_provider_session_id, cancellation_epoch, overflow_kind, COUNT(*) FROM cancel_late_output_overflow GROUP BY scope, normalized_run_id, normalized_provider_session_id, cancellation_epoch, overflow_kind HAVING COUNT(*) > 1;",
    ),
    (
        83,
        "p083_005_enforcement_and_rollback",
        "control-plane/crates/db/migrations/091_p083_005_enforcement_and_rollback.sql",
        &["p083_004_cancel_late_output_overflow"],
        "SELECT COUNT(*) FROM p083_enforcement_mode_transition_journal WHERE transition_state = 'transitioning' AND commit_marker IS NOT NULL;",
    ),
    (
        84,
        "p083_006_durable_monotonic_clock",
        "control-plane/crates/db/migrations/092_p083_006_durable_monotonic_clock.sql",
        &["p083_005_enforcement_and_rollback"],
        "SELECT COUNT(*) FROM durable_monotonic_clock_samples WHERE sample_state = 'baseline';",
    ),
    (
        85,
        "p083_007_provider_cancellation_intent_and_process_fate",
        "control-plane/crates/db/migrations/093_p083_007_provider_cancellation_intent_and_process_fate.sql",
        &["p083_006_durable_monotonic_clock"],
        "SELECT provider_session_id FROM provider_cancellation_intents WHERE intent_state IN ('shutdown_started','settled') AND shutdown_epoch IS NULL;",
    ),
    (
        86,
        "p083_008_signal_dispatching_state",
        "control-plane/crates/db/migrations/094_p083_008_signal_dispatching_state.sql",
        &["p083_007_provider_cancellation_intent_and_process_fate"],
        "SELECT COUNT(*) FROM shutdown_signal_side_effects WHERE intent_state NOT IN ('planned','dispatching','issued','observed','suppressed','identity_mismatch');",
    ),
];

fn p083_migration_sha256(version: i64) -> String {
    crate::migrate::MIGRATOR
        .iter()
        .find(|m| m.version == version)
        .map(|m| format!("{:x}", Sha256::digest(m.sql.as_str().as_bytes())))
        .unwrap_or_else(|| "sha256_unavailable".to_string())
}

/// Query the P083 migration readback rows from the database.
pub async fn p083_migration_readback(pool: &SqlitePool) -> Result<Vec<P083MigrationReadbackRow>> {
    let applied_rows = sqlx::query(
        "SELECT version, installed_on FROM _sqlx_migrations WHERE success = 1 ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .context("query _sqlx_migrations for P083 readback")?;
    let applied_map: std::collections::HashMap<i64, String> = applied_rows
        .into_iter()
        .map(|r| (r.get::<i64, _>("version"), r.get::<String, _>("installed_on")))
        .collect();

    let mut rows = Vec::with_capacity(P083_MIGRATIONS.len());
    for &(version, logical_id, filename, depends_on, verification_query) in P083_MIGRATIONS {
        let (state, applied_at, verification_query_result) = if let Some(installed_on) = applied_map.get(&version) {
            let is_count = verification_query.trim_start().to_ascii_uppercase().starts_with("SELECT COUNT(*)");
            let vq_result = if is_count {
                match sqlx::query(verification_query).fetch_one(pool).await {
                    Ok(row) => match row.try_get::<i64, _>(0).unwrap_or(0) {
                        0 => "zero_rows".into(),
                        n => format!("count:{n}"),
                    },
                    Err(e) => format!("query_error:{e}"),
                }
            } else {
                match sqlx::query(verification_query).fetch_all(pool).await {
                    Ok(vq_rows) if vq_rows.is_empty() => "zero_rows".into(),
                    Ok(vq_rows) => format!("{}_rows", vq_rows.len()),
                    Err(e) => format!("query_error:{e}"),
                }
            };
            ("applied".into(), Some(installed_on.clone()), vq_result)
        } else {
            ("pending".into(), None, "not_run".into())
        };
        rows.push(P083MigrationReadbackRow {
            logical_id: logical_id.into(),
            filename: filename.into(),
            sha256: p083_migration_sha256(version),
            depends_on: depends_on.iter().map(|s| (*s).to_string()).collect(),
            applied_at,
            schema_version: "migration_plan_v1".into(),
            state,
            verification_query_result,
        });
    }
    Ok(rows)
}
