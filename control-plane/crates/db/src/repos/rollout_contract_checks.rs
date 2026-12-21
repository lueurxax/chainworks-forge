use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Row, PgPool};
use uuid::Uuid;

/// Status of a rollout contract check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutContractStatus {
    Pass,
    Fail,
    Waived,
    NotApplicable,
    Timeout,
    Cancelled,
    MissingContract,
    TamperDetected,
    Stale,
}

impl std::fmt::Display for RolloutContractStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Waived => "waived",
            Self::NotApplicable => "not_applicable",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::MissingContract => "missing_contract",
            Self::TamperDetected => "tamper_detected",
            Self::Stale => "stale",
        };
        write!(f, "{s}")
    }
}

impl std::str::FromStr for RolloutContractStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pass" => Ok(Self::Pass),
            "fail" => Ok(Self::Fail),
            "waived" => Ok(Self::Waived),
            "not_applicable" => Ok(Self::NotApplicable),
            "timeout" => Ok(Self::Timeout),
            "cancelled" => Ok(Self::Cancelled),
            "missing_contract" => Ok(Self::MissingContract),
            "tamper_detected" => Ok(Self::TamperDetected),
            "stale" => Ok(Self::Stale),
            other => Err(format!("unknown rollout contract status: {other:?}")),
        }
    }
}

/// Scheduling decision derived from a rollout contract check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutContractDecision {
    Release,
    Hold,
    Waive,
    NotApplicable,
}

impl std::fmt::Display for RolloutContractDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Release => "release",
            Self::Hold => "hold",
            Self::Waive => "waive",
            Self::NotApplicable => "not_applicable",
        };
        write!(f, "{s}")
    }
}

impl std::str::FromStr for RolloutContractDecision {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "release" => Ok(Self::Release),
            "hold" => Ok(Self::Hold),
            "waive" => Ok(Self::Waive),
            "not_applicable" => Ok(Self::NotApplicable),
            other => Err(format!("unknown rollout contract decision: {other:?}")),
        }
    }
}

/// Lifecycle state of a rollout contract check record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutContractLifecycleState {
    Running,
    Terminal,
    Partial,
}

impl std::fmt::Display for RolloutContractLifecycleState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Running => "running",
            Self::Terminal => "terminal",
            Self::Partial => "partial",
        };
        write!(f, "{s}")
    }
}

impl std::str::FromStr for RolloutContractLifecycleState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "running" => Ok(Self::Running),
            "terminal" => Ok(Self::Terminal),
            "partial" => Ok(Self::Partial),
            other => Err(format!(
                "unknown rollout contract lifecycle state: {other:?}"
            )),
        }
    }
}

/// Enforcement mode for the rollout contract preflight.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutContractEnforcementMode {
    Enforce,
    Permissive,
    Disabled,
}

impl std::fmt::Display for RolloutContractEnforcementMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Enforce => "enforce",
            Self::Permissive => "permissive",
            Self::Disabled => "disabled",
        };
        write!(f, "{s}")
    }
}

impl std::str::FromStr for RolloutContractEnforcementMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "enforce" => Ok(Self::Enforce),
            "permissive" => Ok(Self::Permissive),
            "disabled" => Ok(Self::Disabled),
            other => Err(format!(
                "unknown rollout contract enforcement mode: {other:?}"
            )),
        }
    }
}

/// Projection integrity classification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionIntegrity {
    Valid,
    TamperDetected,
    Stale,
}

impl std::fmt::Display for ProjectionIntegrity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Valid => "valid",
            Self::TamperDetected => "tamper_detected",
            Self::Stale => "stale",
        };
        write!(f, "{s}")
    }
}

impl std::str::FromStr for ProjectionIntegrity {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "valid" => Ok(Self::Valid),
            "tamper_detected" => Ok(Self::TamperDetected),
            "stale" => Ok(Self::Stale),
            other => Err(format!("unknown projection integrity: {other:?}")),
        }
    }
}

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
/// Always injects schema_version="rollback_disposition_v1" regardless of stored value.
fn filter_rollback_disposition_readback(stored: &serde_json::Value) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    out.insert(
        "schema_version".to_string(),
        serde_json::Value::String("rollback_disposition_v1".to_string()),
    );
    if let Some(obj) = stored.as_object() {
        for (k, v) in obj {
            match k.as_str() {
                "mode" => {
                    out.insert("mode".to_string(), v.clone());
                }
                "data_loss_risk" => {
                    out.insert("data_loss_risk".to_string(), v.clone());
                }
                "steps" => {
                    out.insert("steps".to_string(), v.clone());
                }
                // schema_version set above; all other keys stripped per rollback_disposition_v1.
                _ => {}
            }
        }
    }
    serde_json::Value::Object(out)
}

impl StoredRolloutContractCheck {
    pub fn operator_readback_json(&self) -> serde_json::Value {
        self.operator_readback_json_for_lane("run_report")
    }

    pub fn operator_readback_json_for_lane(&self, source_lane: &str) -> serde_json::Value {
        let source_lane = match source_lane {
            "run_report" | "mcp" | "release_receipt" | "graphql" => source_lane,
            _ => "run_report",
        };
        let waiver_state = self
            .waiver
            .as_ref()
            .and_then(|waiver| waiver.get("state"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or(if self.waiver.is_some() {
                "active"
            } else {
                "none"
            });
        let waiver_expires_at = self
            .waiver
            .as_ref()
            .and_then(|waiver| waiver.get("expires_at"))
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let waiver_reason_code = self
            .waiver
            .as_ref()
            .and_then(|waiver| waiver.get("reason_code"))
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let enforcement_mode_reason =
            waiver_reason_code.as_str().map(str::to_string).or_else(|| {
                self.diagnostics.iter().find_map(|diagnostic| {
                    diagnostic
                        .strip_prefix("rollout_contract_enforcement_mode_reason=")
                        .map(str::to_string)
                })
            });
        let disabled_reason_code =
            if self.enforcement_mode == RolloutContractEnforcementMode::Disabled {
                enforcement_mode_reason
                    .as_ref()
                    .map(|reason| serde_json::Value::String(reason.clone()))
                    .unwrap_or(serde_json::Value::Null)
            } else {
                serde_json::Value::Null
            };
        let hold_conditions = if self.decision == RolloutContractDecision::Hold {
            self.failure_reasons.clone()
        } else {
            Vec::new()
        };
        let next_steps = match self.decision {
            RolloutContractDecision::Release => {
                vec!["continue_implementation_scheduling".to_string()]
            }
            RolloutContractDecision::Waive => {
                vec!["continue_under_audited_scheduling_time_waiver".to_string()]
            }
            RolloutContractDecision::Hold => {
                vec!["repair_rollout_contract_or_apply_privileged_waiver".to_string()]
            }
            RolloutContractDecision::NotApplicable => {
                vec!["no_rollout_contract_action".to_string()]
            }
        };
        let operator_message = match self.decision {
            RolloutContractDecision::Release => {
                "Rollout contract preflight passed; implementation scheduling may continue."
            }
            RolloutContractDecision::Waive => {
                "Rollout contract preflight was waived by an audited scheduling-time policy."
            }
            RolloutContractDecision::Hold => {
                "Rollout contract preflight held implementation scheduling."
            }
            RolloutContractDecision::NotApplicable => {
                "Rollout contract preflight is not applicable for this run."
            }
        };

        // SEC-P083-HIGH-001: filter rollback_disposition to whitelist-only fields before
        // inserting into the readback JSON for any lane. The camelCase transformer for
        // the GraphQL lane also whitelists, but the upstream value must be clean so that
        // run_report, mcp, and release_receipt lanes never expose extra stored keys.
        let safe_rollback_disposition =
            filter_rollback_disposition_readback(&self.rollback_disposition);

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
            "rollback_disposition": safe_rollback_disposition,
            "enabled_state": if self.enforcement_mode == RolloutContractEnforcementMode::Disabled {
                "disabled"
            } else {
                "enabled"
            },
            "disabled_reason_code": disabled_reason_code,
            "action_id": format!("rollout_contract_check:{}", self.id),
            "operator_message": operator_message,
            "source_lane": source_lane,
            "projection_integrity": self.projection_integrity,
            "cutover_policy_revision": self.cutover_policy_revision,
            "diagnostic_redaction": self.redaction_state,
            "next_steps": next_steps,
            "adoption_metric": self.adoption_metric_summary_json(),
            "updated_at": self.updated_at.to_rfc3339(),
            "rollout_contract_shutdown_deadline_config_state": "not_configured",
            "rollout_contract_command_lease_ttl_config_state": "not_configured",
            "p083_rollback_ttl_expires_at": serde_json::Value::Null,
            "p083_last_preflight_hash": serde_json::Value::Null,
        });
        if source_lane == "graphql" {
            camel_case_operator_readback_json(&readback)
        } else {
            readback
        }
    }

    fn adoption_metric_summary_json(&self) -> serde_json::Value {
        let passed = matches!(
            (&self.status, &self.decision),
            (
                RolloutContractStatus::Pass,
                RolloutContractDecision::Release
            ) | (
                RolloutContractStatus::Waived,
                RolloutContractDecision::Waive
            )
        );
        serde_json::json!({
            "name": "new_applicable_proposals_with_passing_rollout_contract_percent",
            "applicable_proposals": 1,
            "passing_rollout_contracts": if passed { 1 } else { 0 },
            "percent": if passed { 100.0 } else { 0.0 },
            "status": if passed { "pass" } else { "not_green" }
        })
    }
}

fn camel_case_operator_readback_json(value: &serde_json::Value) -> serde_json::Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        let mapped = match key.as_str() {
            "schema_version" => "schemaVersion",
            "authoritative_record_id" => "authoritativeRecordId",
            "run_id" => "runId",
            "proposal_id" => "proposalId",
            "proposal_revision_id" => "proposalRevisionId",
            "backend_decision" => "backendDecision",
            "failure_reasons" => "failureReasons",
            "waiver_state" => "waiverState",
            "waiver_expires_at" => "waiverExpiresAt",
            "enforcement_mode" => "enforcementMode",
            "enforcement_mode_reason" => "enforcementModeReason",
            "hold_conditions" => "holdConditions",
            "rollback_disposition" => "rollbackDisposition",
            "enabled_state" => "enabledState",
            "disabled_reason_code" => "disabledReasonCode",
            "action_id" => "actionId",
            "operator_message" => "operatorMessage",
            "source_lane" => "sourceLane",
            "projection_integrity" => "projectionIntegrity",
            "cutover_policy_revision" => "cutoverPolicyRevision",
            "diagnostic_redaction" => "diagnosticRedaction",
            "next_steps" => "nextSteps",
            "adoption_metric" => "adoptionMetric",
            "updated_at" => "updatedAt",
            other => other,
        };
        let value = if key == "rollback_disposition" {
            camel_case_rollback_disposition_json(value)
        } else if key == "adoption_metric" {
            camel_case_adoption_metric_json(value)
        } else {
            value.clone()
        };
        out.insert(mapped.to_string(), value);
    }
    serde_json::Value::Object(out)
}

/// SEC-P083-HIGH-001: Only the four schema-mandated fields pass through.
/// All other keys are stripped before GraphQL camelCase projection so that no
/// unexpected stored fields can leak through the GraphQL readback lane.
fn camel_case_rollback_disposition_json(value: &serde_json::Value) -> serde_json::Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        match key.as_str() {
            "schema_version" => {
                out.insert("schema_version".to_string(), value.clone());
            }
            "mode" => {
                out.insert("mode".to_string(), value.clone());
            }
            "data_loss_risk" => {
                out.insert("dataLossRisk".to_string(), value.clone());
            }
            "steps" => {
                out.insert("steps".to_string(), value.clone());
            }
            // All other keys stripped — additionalProperties=false per rollback_disposition_v1.
            _ => {}
        }
    }
    serde_json::Value::Object(out)
}

fn camel_case_adoption_metric_json(value: &serde_json::Value) -> serde_json::Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut out = serde_json::Map::new();
    for (key, value) in object {
        out.insert(
            match key.as_str() {
                "applicable_proposals" => "applicableProposals".to_string(),
                "passing_rollout_contracts" => "passingRolloutContracts".to_string(),
                other => other.to_string(),
            },
            value.clone(),
        );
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
    pool: &PgPool,
    input: &UpsertRolloutContractCheck,
    now: DateTime<Utc>,
) -> Result<StoredRolloutContractCheck> {
    let id_str = input.id.to_string();
    let run_id_str = input.run_id.to_string();
    let status_str = input.status.to_string();
    let decision_str = input.decision.to_string();
    let lifecycle_str = input.lifecycle_state.to_string();
    let enforcement_str = input.enforcement_mode.to_string();
    let projection_str = input.projection_integrity.to_string();
    let redaction_state = validate_redaction_state(&input.redaction_state)?;
    let failure_reasons_json =
        serde_json::to_string(&input.failure_reasons).context("serialize failure_reasons")?;
    let diagnostics_json =
        serde_json::to_string(&input.diagnostics).context("serialize diagnostics")?;
    let waiver_json = input
        .waiver
        .as_ref()
        .map(|w| serde_json::to_string(w).context("serialize waiver"))
        .transpose()?;
    let rollback_disposition_json = serde_json::to_string(&input.rollback_disposition)
        .context("serialize rollback_disposition")?;
    let now_str = now.to_rfc3339();

    crate::execute_repository_write!(
        pool,
        "rollout_contract_checks.upsert_rollout_contract_check",
        sqlx::query(
            r#"WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS id, ($2)::text AS run_id, ($3)::text AS proposal_id, ($4)::text AS proposal_revision_id, ($5)::text AS proposal_content_hash, ($6)::text AS contract_object_hash, ($7)::text AS content_snapshot_id, ($8)::text AS checker_version, ($9)::text AS status, ($10)::text AS decision, ($11)::text AS lifecycle_state, ($12)::text AS enforcement_mode, ($13)::text AS failure_reasons_json, ($14)::text AS diagnostics_json, ($15)::text AS waiver_json, ($16)::text AS rollback_disposition_json, ($17)::text AS projection_integrity, ($18)::text AS cutover_policy_revision, ($19)::text AS redaction_state, ($20)::bigint AS retry_count, ($21)::bigint AS preflight_timeout_seconds, ($22)::text AS created_at, ($22)::text AS updated_at
), changed AS (
    UPDATE rollout_contract_checks SET status                  = excluded.status, decision                = excluded.decision, lifecycle_state         = excluded.lifecycle_state, enforcement_mode        = excluded.enforcement_mode, failure_reasons_json    = excluded.failure_reasons_json, diagnostics_json        = excluded.diagnostics_json, waiver_json             = excluded.waiver_json, rollback_disposition_json = excluded.rollback_disposition_json, projection_integrity    = excluded.projection_integrity, cutover_policy_revision = excluded.cutover_policy_revision, redaction_state         = excluded.redaction_state, retry_count             = excluded.retry_count, updated_at              = excluded.updated_at
    FROM proposed excluded WHERE (rollout_contract_checks.id=excluded.id) RETURNING 1
), added AS (
    INSERT INTO rollout_contract_checks (id,run_id,proposal_id,proposal_revision_id,proposal_content_hash,contract_object_hash,content_snapshot_id,checker_version,status,decision,lifecycle_state,enforcement_mode,failure_reasons_json,diagnostics_json,waiver_json,rollback_disposition_json,projection_integrity,cutover_policy_revision,redaction_state,retry_count,preflight_timeout_seconds,created_at,updated_at)
    SELECT excluded.id,excluded.run_id,excluded.proposal_id,excluded.proposal_revision_id,excluded.proposal_content_hash,excluded.contract_object_hash,excluded.content_snapshot_id,excluded.checker_version,excluded.status,excluded.decision,excluded.lifecycle_state,excluded.enforcement_mode,excluded.failure_reasons_json,excluded.diagnostics_json,excluded.waiver_json,excluded.rollback_disposition_json,excluded.projection_integrity,excluded.cutover_policy_revision,excluded.redaction_state,excluded.retry_count,excluded.preflight_timeout_seconds,excluded.created_at,excluded.updated_at FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM rollout_contract_checks WHERE (rollout_contract_checks.id=excluded.id)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added"#,
        )
        .bind(&id_str)
        .bind(&run_id_str)
        .bind(&input.proposal_id)
        .bind(&input.proposal_revision_id)
        .bind(&input.proposal_content_hash)
        .bind(&input.contract_object_hash)
        .bind(&input.content_snapshot_id)
        .bind(&input.checker_version)
        .bind(&status_str)
        .bind(&decision_str)
        .bind(&lifecycle_str)
        .bind(&enforcement_str)
        .bind(&failure_reasons_json)
        .bind(&diagnostics_json)
        .bind(waiver_json.as_deref())
        .bind(&rollback_disposition_json)
        .bind(&projection_str)
        .bind(input.cutover_policy_revision.as_deref())
        .bind(redaction_state)
        .bind(input.retry_count)
        .bind(input.preflight_timeout_seconds)
        .bind(&now_str)
    )
    .context("upsert rollout_contract_checks")?;

    let stored = find_rollout_contract_check(pool, input.id)
        .await?
        .context("rollout contract check not found after upsert")?;
    record_rollout_contract_metric_events(pool, &stored, now).await?;
    Ok(stored)
}

pub async fn find_rollout_contract_check(
    pool: &PgPool,
    id: Uuid,
) -> Result<Option<StoredRolloutContractCheck>> {
    let id_str = id.to_string();
    let row = sqlx::query("SELECT * FROM rollout_contract_checks WHERE id = $1")
        .bind(&id_str)
        .fetch_optional(pool)
        .await
        .context("find rollout_contract_check")?;

    row.map(|r| parse_row(&r)).transpose()
}

pub async fn find_terminal_rollout_contract_check_for_run(
    pool: &PgPool,
    run_id: Uuid,
) -> Result<Option<StoredRolloutContractCheck>> {
    if let Some(reader) = Reader::operator(pool).await? {
        return reader.terminal(&run_id.to_string()).await?
            .as_ref().map(|facts| decode_check(Record::Facts(facts))).transpose();
    }
    let run_id_str = run_id.to_string();
    let row = sqlx::query(
        r#"SELECT * FROM rollout_contract_checks
           WHERE run_id = $1 AND lifecycle_state = 'terminal'
           ORDER BY updated_at DESC LIMIT 1"#,
    )
    .bind(&run_id_str)
    .fetch_optional(pool)
    .await
    .context("find terminal rollout_contract_check for run")?;

    row.map(|r| parse_row(&r)).transpose()
}

pub async fn list_rollout_contract_metric_events_for_run(
    pool: &PgPool,
    run_id: Uuid,
) -> Result<Vec<RolloutContractMetricEvent>> {
    let run_id_str = run_id.to_string();
    let rows = sqlx::query(
        r#"SELECT * FROM rollout_contract_metric_events
           WHERE run_id = $1
           ORDER BY occurred_at ASC, event_id ASC"#,
    )
    .bind(&run_id_str)
    .fetch_all(pool)
    .await
    .context("list rollout contract metric events for run")?;

    rows.iter().map(parse_metric_event_row).collect()
}

async fn record_rollout_contract_metric_events(
    pool: &PgPool,
    check: &StoredRolloutContractCheck,
    occurred_at: DateTime<Utc>,
) -> Result<()> {
    if check.lifecycle_state != RolloutContractLifecycleState::Terminal {
        return Ok(());
    }

    let events = metric_events_for_check(check, occurred_at);
    let check_id = check.id.to_string();
    crate::execute_repository_write!(
        pool,
        "rollout_contract_checks.record_rollout_contract_metric_events",
        sqlx::query(
            "DELETE FROM rollout_contract_metric_events WHERE rollout_contract_check_id = $1"
        )
        .bind(&check_id)
    )
    .context("delete stale rollout contract metric events")?;

    for event in events {
        crate::execute_repository_write!(
            pool,
            "rollout_contract_checks.record_rollout_contract_metric_events",
            sqlx::query(
                r#"INSERT INTO rollout_contract_metric_events
               (event_id, run_id, rollout_contract_check_id, metric_name, labels_json,
                value, unit, occurred_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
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
    let enforcement_mode = check.enforcement_mode.to_string();
    let would_block = rollout_contract_check_would_block(check);
    let failure_reasons = if check.failure_reasons.is_empty() {
        vec!["none".to_string()]
    } else {
        check.failure_reasons.clone()
    };

    for reason in &failure_reasons {
        push_metric(
            &mut events,
            check,
            "rollout_contract_lint_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "status": &status,
                "failure_reason": bounded_metric_label(reason),
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    push_metric(
        &mut events,
        check,
        "rollout_contract_enforcement_mode_total",
        serde_json::json!({
            "proposal_id": &check.proposal_id,
            "mode": &enforcement_mode,
        }),
        1.0,
        "count",
        occurred_at,
    );

    if check.enforcement_mode == RolloutContractEnforcementMode::Permissive {
        push_metric(
            &mut events,
            check,
            "rollout_contract_permissive_dogfood_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "status": &status,
                "would_block": would_block,
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    if check.enforcement_mode == RolloutContractEnforcementMode::Enforce && would_block {
        push_metric(
            &mut events,
            check,
            "rollout_contract_run_start_block_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "reason": bounded_metric_label(primary_failure_reason(check)),
                "enforcement_mode": "enforce",
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    if check.status == RolloutContractStatus::Waived {
        push_metric(
            &mut events,
            check,
            "rollout_contract_waiver_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "reason": bounded_metric_label(waiver_reason(check)),
                "waiver_state": waiver_state(check),
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    if check.status == RolloutContractStatus::Cancelled {
        push_metric(
            &mut events,
            check,
            "rollout_contract_preflight_cancelled_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "reason": bounded_metric_label(primary_failure_reason(check)),
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    if check
        .failure_reasons
        .iter()
        .any(|reason| reason == "rollout_contract_preflight_retry_exhausted")
    {
        push_metric(
            &mut events,
            check,
            "rollout_contract_retry_exhausted_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "failure_class": "infrastructure",
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    if check.projection_integrity != ProjectionIntegrity::Valid {
        let projection_integrity = check.projection_integrity.to_string();
        push_metric(
            &mut events,
            check,
            "rollout_contract_tamper_or_stale_projection_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "projection_integrity": &projection_integrity,
            }),
            1.0,
            "count",
            occurred_at,
        );
        push_metric(
            &mut events,
            check,
            "rollout_contract_hash_drift_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "drift_class": &projection_integrity,
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    if check
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.contains("partial") && diagnostic.contains("recovered"))
    {
        push_metric(
            &mut events,
            check,
            "rollout_contract_partial_write_recovered_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "recovery": "projection_rewrite",
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    for followup in late_followup_reasons(check) {
        push_metric(
            &mut events,
            check,
            "late_rollout_evidence_followup_total",
            serde_json::json!({
                "proposal_id": &check.proposal_id,
                "followup_type": bounded_metric_label(followup),
            }),
            1.0,
            "count",
            occurred_at,
        );
    }

    events
}

fn push_metric(
    events: &mut Vec<RolloutContractMetricEvent>,
    check: &StoredRolloutContractCheck,
    metric_name: &str,
    labels_json: serde_json::Value,
    value: f64,
    unit: &str,
    occurred_at: DateTime<Utc>,
) {
    events.push(RolloutContractMetricEvent {
        event_id: format!("rollout-contract:{}:{:03}", check.id, events.len()),
        run_id: check.run_id.to_string(),
        rollout_contract_check_id: check.id.to_string(),
        metric_name: metric_name.to_string(),
        labels_json,
        value,
        unit: unit.to_string(),
        occurred_at,
    });
}

fn rollout_contract_check_would_block(check: &StoredRolloutContractCheck) -> bool {
    let green = matches!(
        (&check.status, &check.decision),
        (
            RolloutContractStatus::Pass,
            RolloutContractDecision::Release
        ) | (
            RolloutContractStatus::Waived,
            RolloutContractDecision::Waive
        ) | (
            RolloutContractStatus::NotApplicable,
            RolloutContractDecision::NotApplicable
        )
    );
    !green && check.enforcement_mode != RolloutContractEnforcementMode::Disabled
}

fn primary_failure_reason(check: &StoredRolloutContractCheck) -> &str {
    check
        .failure_reasons
        .first()
        .map(String::as_str)
        .unwrap_or_else(|| match check.status {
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

fn waiver_state(check: &StoredRolloutContractCheck) -> &str {
    check
        .waiver
        .as_ref()
        .and_then(|waiver| waiver.get("state"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("active")
}

fn waiver_reason(check: &StoredRolloutContractCheck) -> &str {
    check
        .waiver
        .as_ref()
        .and_then(|waiver| waiver.get("reason_code"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("scheduling_time_waiver")
}

fn late_followup_reasons(check: &StoredRolloutContractCheck) -> Vec<&str> {
    check
        .failure_reasons
        .iter()
        .filter_map(|reason| match reason.as_str() {
            reason if reason.contains("missing_metrics") => Some("missing_metrics"),
            reason if reason.contains("missing_readback") => Some("missing_readback"),
            reason if reason.contains("missing_gate") => Some("missing_gate_alias"),
            reason if reason.contains("missing_operator_report_fields") => {
                Some("missing_operator_report_fields")
            }
            _ => None,
        })
        .collect()
}

fn bounded_metric_label(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' | '.' | ':' => ch,
            _ => '_',
        })
        .take(96)
        .collect()
}

use crate::session_store::reader::{Reader, diagnostics::Record};

fn parse_row(row: &sqlx::postgres::PgRow) -> Result<StoredRolloutContractCheck> {
    decode_check(Record::Local(row))
}

fn decode_check(row: Record<'_>) -> Result<StoredRolloutContractCheck> {
    let id_str: String = row.field("id")?;
    let run_id_str: String = row.field("run_id")?;
    let status_str: String = row.field("status")?;
    let decision_str: String = row.field("decision")?;
    let lifecycle_str: String = row.field("lifecycle_state")?;
    let enforcement_str: String = row.field("enforcement_mode")?;
    let projection_str: String = row.field("projection_integrity")?;
    let failure_reasons_json: String = row.field("failure_reasons_json")?;
    let diagnostics_json: String = row.field("diagnostics_json")?;
    let waiver_json: Option<String> = row.field("waiver_json")?;
    let rollback_disposition_json: String = match &row {
        Record::Local(local) => local.try_get("rollback_disposition_json")
            .unwrap_or_else(|_| default_rollback_disposition_json()),
        Record::Facts(_) => row.field("rollback_disposition_json")?,
    };
    let created_at_str: String = row.field("created_at")?;
    let updated_at_str: String = row.field("updated_at")?;

    Ok(StoredRolloutContractCheck {
        id: id_str.parse().context("parse rollout_contract_check id")?,
        run_id: run_id_str
            .parse()
            .context("parse rollout_contract_check run_id")?,
        proposal_id: row.field("proposal_id")?,
        proposal_revision_id: row.field("proposal_revision_id")?,
        proposal_content_hash: row.field("proposal_content_hash")?,
        contract_object_hash: row.field("contract_object_hash")?,
        content_snapshot_id: row.field("content_snapshot_id")?,
        checker_version: row.field("checker_version")?,
        status: status_str.parse().map_err(|e| anyhow::anyhow!("{e}"))?,
        decision: decision_str.parse().map_err(|e| anyhow::anyhow!("{e}"))?,
        lifecycle_state: lifecycle_str.parse().map_err(|e| anyhow::anyhow!("{e}"))?,
        enforcement_mode: enforcement_str
            .parse()
            .map_err(|e| anyhow::anyhow!("{e}"))?,
        failure_reasons: serde_json::from_str(&failure_reasons_json)
            .context("parse failure_reasons_json")?,
        diagnostics: serde_json::from_str(&diagnostics_json).context("parse diagnostics_json")?,
        waiver: waiver_json
            .map(|j| serde_json::from_str::<serde_json::Value>(&j).context("parse waiver_json"))
            .transpose()?,
        rollback_disposition: serde_json::from_str(&rollback_disposition_json)
            .context("parse rollback_disposition_json")?,
        projection_integrity: projection_str.parse().map_err(|e| anyhow::anyhow!("{e}"))?,
        cutover_policy_revision: row.field("cutover_policy_revision")?,
        redaction_state: row.field("redaction_state")?,
        retry_count: row.field("retry_count")?,
        preflight_timeout_seconds: row.field("preflight_timeout_seconds")?,
        created_at: DateTime::parse_from_rfc3339(&created_at_str)
            .context("parse created_at")?
            .with_timezone(&Utc),
        updated_at: DateTime::parse_from_rfc3339(&updated_at_str)
            .context("parse updated_at")?
            .with_timezone(&Utc),
    })
}

fn default_rollback_disposition_json() -> String {
    serde_json::json!({
        "mode": "not_applicable",
        "data_loss_risk": "none",
        "steps": []
    })
    .to_string()
}

fn parse_metric_event_row(row: &sqlx::postgres::PgRow) -> Result<RolloutContractMetricEvent> {
    let labels_raw: String = row.get("labels_json");
    let occurred_raw: String = row.get("occurred_at");
    Ok(RolloutContractMetricEvent {
        event_id: row.get("event_id"),
        run_id: row.get("run_id"),
        rollout_contract_check_id: row.get("rollout_contract_check_id"),
        metric_name: row.get("metric_name"),
        labels_json: serde_json::from_str(&labels_raw)
            .context("parse rollout contract metric labels_json")?,
        value: row.get("value"),
        unit: row.get("unit"),
        occurred_at: DateTime::parse_from_rfc3339(&occurred_raw)
            .context("parse rollout contract metric occurred_at")?
            .with_timezone(&Utc),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;

    async fn test_pool() -> (TempDir, PgPool) {
        let dir = TempDir::new().unwrap();
        let url = format!("{}", dir.path().join("test.db").display());
        let pool = crate::pg_fixture::open(&url).await.unwrap();
        let writer = Arc::new(crate::writer::DbWriter::new(pool.clone()));
        crate::writer::register_shared_writer(&pool, writer)
            .await
            .unwrap();
        (dir, pool)
    }

    fn make_input(run_id: Uuid) -> UpsertRolloutContractCheck {
        UpsertRolloutContractCheck {
            id: Uuid::new_v4(),
            run_id,
            proposal_id: "proposal-084".to_string(),
            proposal_revision_id: "p084-r5".to_string(),
            proposal_content_hash: "sha256:abc".to_string(),
            contract_object_hash: "sha256:def".to_string(),
            content_snapshot_id: "snap-test".to_string(),
            checker_version: "1.0.0".to_string(),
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
            cutover_policy_revision: Some("p084-cutover-v1".to_string()),
            redaction_state: "none".to_string(),
            retry_count: 0,
            preflight_timeout_seconds: 45,
        }
    }

    #[tokio::test]
    async fn upsert_and_find_roundtrip() {
        let (_dir, pool) = test_pool().await;
        let run_id = Uuid::new_v4();
        let input = make_input(run_id);
        let check_id = input.id;
        let now = Utc::now();

        let stored = upsert_rollout_contract_check(&pool, &input, now)
            .await
            .unwrap();
        assert_eq!(stored.id, check_id);
        assert_eq!(stored.run_id, run_id);
        assert_eq!(stored.status, RolloutContractStatus::Pass);
        assert_eq!(stored.decision, RolloutContractDecision::Release);
        assert_eq!(
            stored.lifecycle_state,
            RolloutContractLifecycleState::Terminal
        );
        assert_eq!(
            stored.enforcement_mode,
            RolloutContractEnforcementMode::Enforce
        );
        assert!(stored.failure_reasons.is_empty());
        assert_eq!(
            stored.cutover_policy_revision.as_deref(),
            Some("p084-cutover-v1")
        );

        let found = find_rollout_contract_check(&pool, check_id)
            .await
            .unwrap()
            .expect("should find by id");
        assert_eq!(found.id, check_id);
        assert_eq!(found.proposal_id, "proposal-084");
    }

    #[tokio::test]
    async fn find_terminal_for_run() {
        let (_dir, pool) = test_pool().await;
        let run_id = Uuid::new_v4();
        let now = Utc::now();

        let mut input = make_input(run_id);
        input.lifecycle_state = RolloutContractLifecycleState::Running;
        upsert_rollout_contract_check(&pool, &input, now)
            .await
            .unwrap();

        let not_terminal = find_terminal_rollout_contract_check_for_run(&pool, run_id)
            .await
            .unwrap();
        assert!(not_terminal.is_none());

        let mut terminal_input = make_input(run_id);
        terminal_input.lifecycle_state = RolloutContractLifecycleState::Terminal;
        upsert_rollout_contract_check(&pool, &terminal_input, now)
            .await
            .unwrap();

        let found = find_terminal_rollout_contract_check_for_run(&pool, run_id)
            .await
            .unwrap()
            .expect("should find terminal record");
        assert_eq!(
            found.lifecycle_state,
            RolloutContractLifecycleState::Terminal
        );
    }

    #[tokio::test]
    async fn upsert_updates_status_on_conflict() {
        let (_dir, pool) = test_pool().await;
        let run_id = Uuid::new_v4();
        let now = Utc::now();
        let input = make_input(run_id);
        let check_id = input.id;

        upsert_rollout_contract_check(&pool, &input, now)
            .await
            .unwrap();

        let updated_input = UpsertRolloutContractCheck {
            id: check_id,
            run_id,
            status: RolloutContractStatus::Fail,
            decision: RolloutContractDecision::Hold,
            failure_reasons: vec!["missing_metrics".to_string()],
            ..make_input(run_id)
        };
        let updated = upsert_rollout_contract_check(&pool, &updated_input, now)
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
            failure_reasons: vec!["missing_metrics".to_string()],
            ..make_input(run_id)
        };
        let check_id = input.id.to_string();

        upsert_rollout_contract_check(&pool, &input, now)
            .await
            .unwrap();

        let events = list_rollout_contract_metric_events_for_run(&pool, run_id)
            .await
            .unwrap();
        assert!(events.iter().any(|event| {
            event.metric_name == "rollout_contract_lint_total"
                && event.labels_json["failure_reason"] == "missing_metrics"
        }));
        assert!(events
            .iter()
            .any(|event| event.metric_name == "rollout_contract_enforcement_mode_total"));
        assert!(events.iter().any(|event| {
            event.metric_name == "rollout_contract_run_start_block_total"
                && event.labels_json["reason"] == "missing_metrics"
        }));
        assert!(events
            .iter()
            .any(|event| event.metric_name == "late_rollout_evidence_followup_total"));

        let updated = UpsertRolloutContractCheck {
            id: input.id,
            run_id,
            status: RolloutContractStatus::Pass,
            decision: RolloutContractDecision::Release,
            failure_reasons: vec![],
            ..make_input(run_id)
        };
        upsert_rollout_contract_check(&pool, &updated, now)
            .await
            .unwrap();

        let updated_events = list_rollout_contract_metric_events_for_run(&pool, run_id)
            .await
            .unwrap();
        assert!(updated_events
            .iter()
            .all(|event| event.rollout_contract_check_id == check_id));
        assert!(!updated_events
            .iter()
            .any(|event| event.metric_name == "rollout_contract_run_start_block_total"));
    }

    #[tokio::test]
    async fn upsert_rejects_non_canonical_redaction_state() {
        let (_dir, pool) = test_pool().await;
        let mut input = make_input(Uuid::new_v4());
        input.redaction_state = "bounded".to_string();

        let error = upsert_rollout_contract_check(&pool, &input, Utc::now())
            .await
            .expect_err("non-canonical diagnostic redaction state must not persist");

        assert!(
            error.to_string().contains("redaction_state"),
            "error should name the invalid redaction_state: {error:#}"
        );
    }

    #[test]
    fn operator_readback_json_exposes_required_decision_surface() {
        let run_id = Uuid::new_v4();
        let mut check = make_input(run_id);
        check.status = RolloutContractStatus::Fail;
        check.decision = RolloutContractDecision::Hold;
        check.failure_reasons = vec!["missing_rollout_contract_check".to_string()];
        check.waiver = Some(serde_json::json!({
            "state": "active",
            "expires_at": "2026-05-03T00:00:00Z",
            "reason_code": "emergency_override"
        }));
        check.redaction_state = "partial".to_string();

        let stored = StoredRolloutContractCheck {
            id: check.id,
            run_id: check.run_id,
            proposal_id: check.proposal_id,
            proposal_revision_id: check.proposal_revision_id,
            proposal_content_hash: check.proposal_content_hash,
            contract_object_hash: check.contract_object_hash,
            content_snapshot_id: check.content_snapshot_id,
            checker_version: check.checker_version,
            status: check.status,
            decision: check.decision,
            lifecycle_state: check.lifecycle_state,
            enforcement_mode: check.enforcement_mode,
            failure_reasons: check.failure_reasons,
            diagnostics: check.diagnostics,
            waiver: check.waiver,
            rollback_disposition: check.rollback_disposition,
            projection_integrity: check.projection_integrity,
            cutover_policy_revision: check.cutover_policy_revision,
            redaction_state: check.redaction_state,
            retry_count: check.retry_count,
            preflight_timeout_seconds: check.preflight_timeout_seconds,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let readback = stored.operator_readback_json();
        assert_eq!(readback["schema_version"], "operator_readback_v1");
        assert_eq!(readback["status"], "fail");
        assert_eq!(readback["backend_decision"], "hold");
        assert_eq!(readback["waiver_state"], "active");
        assert_eq!(readback["enforcement_mode_reason"], "emergency_override");
        assert_eq!(
            readback["hold_conditions"],
            serde_json::json!(["missing_rollout_contract_check"])
        );
        assert_eq!(readback["projection_integrity"], "valid");
        assert_eq!(
            readback["rollback_disposition"]["mode"],
            "feature_flag_disable_or_enforcement_mode_permissive"
        );
        assert_eq!(readback["source_lane"], "run_report");
        assert_eq!(
            stored.operator_readback_json_for_lane("release_receipt")["source_lane"],
            "release_receipt"
        );
        let graphql = stored.operator_readback_json_for_lane("graphql");
        assert_eq!(graphql["schemaVersion"], "operator_readback_v1");
        assert_eq!(graphql["backendDecision"], "hold");
        assert_eq!(graphql["sourceLane"], "graphql");
        assert_eq!(
            graphql["rollbackDisposition"]["dataLossRisk"],
            serde_json::json!("none")
        );
        assert_eq!(
            graphql["adoptionMetric"]["name"],
            "new_applicable_proposals_with_passing_rollout_contract_percent"
        );
        assert_eq!(readback["adoption_metric"]["applicable_proposals"], 1);
        assert_eq!(readback["diagnostic_redaction"], "partial");
        assert!(readback["action_id"]
            .as_str()
            .unwrap()
            .starts_with("rollout_contract_check:"));
    }
}

// ── P083 migration readback ─────────────────────────────────────────────────

/// Metadata for a single P083 migration in the operator readback lane.
/// Per migration_plan_v1: every release receipt, run_report, GraphQL, and MCP
/// rollout readback lane exposes logical_id, filename, sha256, dependencies,
/// applied_at, schema_version, state, and verification_query_result.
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

/// Static descriptor for a P083 migration, used to build readback rows.
struct P083MigrationDescriptor {
    version: i64,
    logical_id: &'static str,
    filename: &'static str,
    // Preserve the migration_plan_v1 identity across the PostgreSQL cutover.
    definition_sha256: &'static str,
    depends_on: &'static [&'static str],
    verification_query: &'static str,
}

/// The original files identify the logical migration_plan_v1 definitions.
/// PostgreSQL installs their constraints as part of the execution schema and
/// verifies each corresponding invariant on the new namespace before commit.
impl P083MigrationDescriptor {
    fn readback(&self, installed: Option<String>, result: String) -> P083MigrationReadbackRow {
        P083MigrationReadbackRow {
            logical_id: self.logical_id.to_owned(),
            filename: self.filename.to_owned(),
            sha256: self.definition_sha256.to_owned(),
            depends_on: self.depends_on.iter().map(|s| s.to_string()).collect(),
            state: if installed.is_some() { "applied" } else { "pending" }.into(),
            applied_at: installed,
            schema_version: "migration_plan_v1".into(),
            verification_query_result: result,
        }
    }
}

/// Called exactly once, inside the transaction that creates a fresh owner.
/// Never mark an existing namespace applied on startup or reconstruct missing
/// evidence during recovery. The ledger travels in the sealed execution image.
pub(crate) async fn verify_initial_p083_installation(
    conn: &mut sqlx::PgConnection,
    owner: &str,
) -> Result<()> {
    sqlx::query("SELECT set_config('chainworks.store_id',$1,true),
                        set_config('search_path','pg_catalog,forge',true)")
        .bind(owner)
        .execute(&mut *conn)
        .await?;
    let installed = Utc::now().to_rfc3339();
    for migration in P083_MIGRATIONS {
        let sql = migration.verification_query;
        let violations = if sql.starts_with("SELECT COUNT(*)") {
            sqlx::query_scalar::<_, i64>(sql).fetch_one(&mut *conn).await?
        } else {
            i64::from(sqlx::query(sql).fetch_optional(&mut *conn).await?.is_some())
        };
        anyhow::ensure!(violations == 0, "p083_initial_invariant_failed");
        let facts = serde_json::json!({
            "version": migration.version, "installed_on": installed, "success": 1,
            "execution_revision": crate::session_store::connection::REVISION,
            "sha256": migration.definition_sha256,
        });
        sqlx::query("INSERT INTO public.publication_guards(store_id,relation,identity,facts)
                     VALUES($1,'control_p083_migrations',$2,$3)")
            .bind(owner)
            .bind(migration.version.to_string())
            .bind(facts)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

const P083_MIGRATIONS: &[P083MigrationDescriptor] = &[
    P083MigrationDescriptor {
        version: 87,
        logical_id: "p083_001_artifact_lineage_report_kind",
        filename: "control-plane/crates/db/migrations/087_p083_001_artifact_lineage_report_kind.sql",
        definition_sha256: "3ccb22b756dcd9dad5d651f2cb0c0ce4b6d50e6baf2fcd160dc28ede7eb41994",
        depends_on: &[],
        verification_query: "SELECT artifact_id FROM artifact_lineage WHERE artifact_role = 'report' AND active = 1 AND (report_kind IS NULL OR report_kind NOT IN ('proposal_current','proposal_revision_summary','proposal_feedback_coverage','review_summary','run_report','release_receipt','evidence_pack'));",
    },
    P083MigrationDescriptor {
        version: 88,
        logical_id: "p083_002_command_idempotency_generations",
        filename: "control-plane/crates/db/migrations/088_p083_002_command_idempotency_generations.sql",
        definition_sha256: "4ec5aff57d1abe698393c2b05636022b7830545bdc8b686eb2142a49bd182581",
        depends_on: &["p083_001_artifact_lineage_report_kind"],
        verification_query: "SELECT principal_id, request_id, lease_generation, COUNT(*) FROM command_idempotency GROUP BY principal_id, request_id, lease_generation HAVING COUNT(*) > 1;",
    },
    P083MigrationDescriptor {
        version: 89,
        logical_id: "p083_003_shutdown_receipts_and_signals",
        filename: "control-plane/crates/db/migrations/089_p083_003_shutdown_receipts_and_signals.sql",
        definition_sha256: "5f17e34f887dbc1236d9e38ffda292e32040a693fda44619fc74410e5d9ec22c",
        depends_on: &["p083_002_command_idempotency_generations"],
        verification_query: "SELECT receipt_id FROM shutdown_interrupted_receipts WHERE (interrupted_state = 'queued_no_signal' AND queue_rank IS NULL) OR (interrupted_state <> 'queued_no_signal' AND queue_rank IS NOT NULL);",
    },
    P083MigrationDescriptor {
        version: 90,
        logical_id: "p083_004_cancel_late_output_overflow",
        filename: "control-plane/crates/db/migrations/090_p083_004_cancel_late_output_overflow.sql",
        definition_sha256: "7813d51d4a9ec8e93d1840e6618a91bf888abd461caa26a3d68c7e29d4e0a2f3",
        depends_on: &["p083_003_shutdown_receipts_and_signals"],
        verification_query: "SELECT scope, normalized_run_id, normalized_provider_session_id, cancellation_epoch, overflow_kind, COUNT(*) FROM cancel_late_output_overflow GROUP BY scope, normalized_run_id, normalized_provider_session_id, cancellation_epoch, overflow_kind HAVING COUNT(*) > 1;",
    },
    P083MigrationDescriptor {
        version: 91,
        logical_id: "p083_005_enforcement_and_rollback",
        filename: "control-plane/crates/db/migrations/091_p083_005_enforcement_and_rollback.sql",
        definition_sha256: "b4bf841234167746e553f460dfca9f3d43706a7fa206a2514900dd30a18f0707",
        depends_on: &["p083_004_cancel_late_output_overflow"],
        verification_query: "SELECT COUNT(*) FROM p083_enforcement_mode_transition_journal WHERE transition_state = 'transitioning' AND commit_marker IS NOT NULL;",
    },
    P083MigrationDescriptor {
        version: 92,
        logical_id: "p083_006_durable_monotonic_clock",
        filename: "control-plane/crates/db/migrations/092_p083_006_durable_monotonic_clock.sql",
        definition_sha256: "cbde9e6662cfe55cbda5cd13b120bf6029eafbbed2eee4d6d3fa3a9c2e44e46a",
        depends_on: &["p083_005_enforcement_and_rollback"],
        verification_query: "SELECT COUNT(*) FROM durable_monotonic_clock_samples WHERE sample_state = 'baseline';",
    },
    P083MigrationDescriptor {
        version: 93,
        logical_id: "p083_007_provider_cancellation_intent_and_process_fate",
        filename: "control-plane/crates/db/migrations/093_p083_007_provider_cancellation_intent_and_process_fate.sql",
        definition_sha256: "85f89614adfe72cd251ae30faa53a07938e342d8667094ec7569606955702900",
        depends_on: &["p083_006_durable_monotonic_clock"],
        verification_query: "SELECT provider_session_id FROM provider_cancellation_intents WHERE intent_state IN ('shutdown_started','settled') AND shutdown_epoch IS NULL;",
    },
    P083MigrationDescriptor {
        version: 94,
        logical_id: "p083_008_signal_dispatching_state",
        filename: "control-plane/crates/db/migrations/094_p083_008_signal_dispatching_state.sql",
        definition_sha256: "749d02ae23713f4a6e0a31ef9a2516d6ae0cf5d3d7db5a93089a5de48ece5356",
        depends_on: &["p083_007_provider_cancellation_intent_and_process_fate"],
        verification_query: "SELECT COUNT(*) FROM shutdown_signal_side_effects WHERE intent_state NOT IN ('planned','dispatching','issued','observed','suppressed','identity_mismatch');",
    },
];

/// The historical names and file digests are immutable receipt identifiers.
/// The PostgreSQL catalog, installation checks and live verification queries
/// participate in the build fingerprint. No historical DDL is loaded.
pub async fn p083_migration_readback(pool: &PgPool) -> Result<Vec<P083MigrationReadbackRow>> {
    if let Some(reader) = crate::session_store::reader::Reader::operator(pool).await? {
        let counts = reader.migrations().await?;
        let mut rows = Vec::with_capacity(P083_MIGRATIONS.len());
        for desc in P083_MIGRATIONS {
            let Some((_, installed, count, checksum)) = counts.iter().find(|r| r.0 == desc.version) else {
                rows.push(desc.readback(None, "not_run".into()));
                continue;
            };
            anyhow::ensure!(checksum == desc.definition_sha256, "p083_definition_changed");
            let result = if *count == 0 {
                "zero_rows".to_owned()
            } else if desc.verification_query.starts_with("SELECT COUNT(*)") {
                format!("count:{count}")
            } else {
                format!("{count}_rows")
            };
            rows.push(desc.readback(Some(installed.clone()), result));
        }
        return Ok(rows);
    }
    anyhow::bail!("execution_owner_required")
}
