//! P083 GraphQL types: RollbackDispositionJSON scalar with output validation.
//!
//! rollback_disposition_json_v1 contract: resolvers validate every
//! rollback_disposition output value against rollback_disposition_v1 before
//! serialization. The schema_version wrapper is added by the readback builder;
//! the inline rollout_contract_v1 rollback_disposition object does not carry it.

use async_graphql::{
    Enum, InputValueError, InputValueResult, Json, Scalar, ScalarType, SimpleObject, Union, Value,
};
use serde::{Deserialize, Serialize};

/// P083 CallerRequestId input scalar.
///
/// The public GraphQL SDL must expose this as a distinct scalar rather than a
/// plain String so lifecycle callers cannot accidentally treat request ids as
/// free-form diagnostic text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallerRequestId(String);

impl CallerRequestId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for CallerRequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn validate_caller_request_id_scalar(raw: &str) -> Result<(), String> {
    if raw.trim() != raw {
        return Err("CallerRequestId must not include leading or trailing whitespace".into());
    }
    if raw.to_ascii_lowercase() != raw {
        return Err("CallerRequestId must be lowercase".into());
    }
    let parsed = uuid::Uuid::parse_str(raw)
        .map_err(|_| "CallerRequestId must be a dashed UUID".to_string())?;
    if parsed.get_version_num() != 4 {
        return Err("CallerRequestId must be a UUIDv4".into());
    }
    if parsed.hyphenated().to_string() != raw {
        return Err("CallerRequestId must use canonical dashed UUID form".into());
    }
    Ok(())
}

#[Scalar(name = "CallerRequestId")]
impl ScalarType for CallerRequestId {
    fn parse(value: Value) -> InputValueResult<Self> {
        match value {
            Value::String(raw) => {
                validate_caller_request_id_scalar(&raw).map_err(InputValueError::custom)?;
                Ok(Self(raw))
            }
            _ => Err(InputValueError::expected_type(value)),
        }
    }

    fn to_value(&self) -> Value {
        Value::String(self.0.clone())
    }
}

#[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
#[graphql(name = "DenialReason", rename_items = "snake_case")]
pub enum DenialReason {
    MissingCallerRequestId,
    MalformedRequestId,
    PrincipalClassNotAllowed,
    LifecycleStateInvalid,
    SchemaInvalid,
    AdditionalPropertiesRejected,
    RollbackTargetRequired,
    RollbackTargetInvalid,
    RequestIntentMismatch,
    IdempotencyInFlight,
    IdempotencyReplayed,
    IdempotencyExpiredReacquired,
    OperatorRequired,
    P083OperatorRequired,
    ProviderSessionNotFound,
    RunNotFound,
    StageNotRetryable,
    ApprovalNotActionable,
    SideEffectNotReconcilable,
    EnforcementModeTransitionDenied,
    IdentityAmbiguous,
    IdempotencyReplayCorrupt,
    IdempotencyTerminalFailure,
    Internal,
}

#[derive(SimpleObject, Clone, Debug)]
#[graphql(name = "DenialPayload")]
pub struct DenialPayload {
    pub reason: DenialReason,
    pub message: String,
    pub retry_after_seconds: Option<i32>,
}

/// Required fields in a rollback_disposition_v1 value.
/// Per rollback_disposition_json_v1.required_fields (schema_version, mode, data_loss_risk, steps).
const REQUIRED_FIELDS: &[&str] = &["schema_version", "mode", "data_loss_risk", "steps"];
/// Allowed fields per additionalProperties=false in rollback_disposition_v1.
const ALLOWED_FIELDS: &[&str] = &["schema_version", "mode", "data_loss_risk", "steps"];
const ALLOWED_DATA_LOSS_RISK: &[&str] = &["none", "low", "medium", "high"];

/// Validation error codes surfaced in the GraphQL error extensions when a
/// rollback_disposition value fails output validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackDispositionValidationError {
    MissingField(&'static str),
    InvalidSchemaVersion,
    InvalidModeType,
    InvalidStepsType,
    /// data_loss_risk is present but is not a JSON string (e.g., a number, null, or object).
    InvalidDataLossRiskType,
    InvalidDataLossRisk(String),
    NotAnObject,
    /// Per additionalProperties=false: extra fields beyond the four schema-mandated ones.
    ExtraProperty(String),
}

impl std::fmt::Display for RollbackDispositionValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingField(field) => write!(f, "rollback_disposition_v1 missing required field: {field}"),
            Self::InvalidSchemaVersion => write!(f, "rollback_disposition_v1 schema_version must be \"rollback_disposition_v1\""),
            Self::InvalidModeType => write!(f, "rollback_disposition_v1 mode must be a string"),
            Self::InvalidStepsType => write!(f, "rollback_disposition_v1 steps must be an array"),
            Self::InvalidDataLossRiskType => write!(f, "rollback_disposition_v1 data_loss_risk must be a string (none, low, medium, or high)"),
            Self::InvalidDataLossRisk(v) => write!(f, "rollback_disposition_v1 invalid data_loss_risk: {v:?}"),
            Self::NotAnObject => write!(f, "rollback_disposition_v1 value must be a JSON object"),
            Self::ExtraProperty(k) => write!(f, "rollback_disposition_v1 extra property not allowed (additionalProperties=false): {k}"),
        }
    }
}

/// Validate a JSON value against rollback_disposition_v1.
///
/// Per output_validation_rule: called before serialization at the resolver level.
/// Asserts schema_version, type-checks mode and steps, and rejects invalid data_loss_risk.
pub fn validate_rollback_disposition_v1(
    value: &serde_json::Value,
) -> Result<(), RollbackDispositionValidationError> {
    let obj = value
        .as_object()
        .ok_or(RollbackDispositionValidationError::NotAnObject)?;

    for field in REQUIRED_FIELDS {
        if !obj.contains_key(*field) {
            return Err(RollbackDispositionValidationError::MissingField(field));
        }
    }

    // schema_version must equal the canonical value.
    if obj.get("schema_version").and_then(|v| v.as_str()) != Some("rollback_disposition_v1") {
        return Err(RollbackDispositionValidationError::InvalidSchemaVersion);
    }

    // mode must be a string.
    if !obj.get("mode").map_or(false, |v| v.is_string()) {
        return Err(RollbackDispositionValidationError::InvalidModeType);
    }

    // steps must be an array.
    if !obj.get("steps").map_or(false, |v| v.is_array()) {
        return Err(RollbackDispositionValidationError::InvalidStepsType);
    }

    // data_loss_risk is required (listed in REQUIRED_FIELDS) and must be a string.
    // Using .and_then(|v| v.as_str()) would silently ignore numeric/null/object values,
    // so we first confirm the value is a string type before checking its domain.
    let dlr_val = obj
        .get("data_loss_risk")
        .expect("checked in REQUIRED_FIELDS loop above");
    match dlr_val.as_str() {
        None => {
            return Err(RollbackDispositionValidationError::InvalidDataLossRiskType);
        }
        Some(dlr) => {
            if !ALLOWED_DATA_LOSS_RISK.contains(&dlr) {
                return Err(RollbackDispositionValidationError::InvalidDataLossRisk(
                    dlr.to_string(),
                ));
            }
        }
    }

    // Per rollback_disposition_json_v1.mcp_schema_rule: additionalProperties=false.
    // Reject any key beyond the four schema-mandated fields.
    for key in obj.keys() {
        if !ALLOWED_FIELDS.contains(&key.as_str()) {
            return Err(RollbackDispositionValidationError::ExtraProperty(
                key.clone(),
            ));
        }
    }

    Ok(())
}

/// Wrap an inline rollout_contract_v1 rollback_disposition (which lacks
/// schema_version) into a rollback_disposition_v1 readback object.
///
/// The canonical schema_version is set by this function and is never
/// overridden by an inline field. Steps are NOT synthesised when absent —
/// callers validate the result via `RollbackDispositionJSON::validated` and
/// treat validation failure as None rather than silently propagating empty
/// provenance (P083-SEC-LOW-005).
/// SEC-P083-HIGH-001: Only the four schema-mandated fields (mode, data_loss_risk,
/// steps, schema_version) are allowed in readback output. All other keys from the
/// stored inline object are silently stripped to prevent unexpected diagnostic or
/// secret-bearing fields from leaking through GraphQL/MCP/run_report/release_receipt.
/// The canonical schema_version is always set by this function and is never
/// overridden by an inline field.
pub fn wrap_rollback_disposition_for_readback(inline: &serde_json::Value) -> serde_json::Value {
    let mut out = serde_json::json!({ "schema_version": "rollback_disposition_v1" });
    if let Some(obj) = inline.as_object() {
        for (k, v) in obj {
            match k.as_str() {
                "mode" | "steps" => out[k] = v.clone(),
                "data_loss_risk" | "dataLossRisk" => out["data_loss_risk"] = v.clone(),
                _ => {}
            }
        }
    }
    out
}

/// RollbackDispositionJSON: a GraphQL output scalar that validates every
/// rollback_disposition value against rollback_disposition_v1 before serialization.
///
/// Per rollback_disposition_json_v1.output_validation_rule: validation happens at
/// the resolver level, not in the scalar parser.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RollbackDispositionJSON(pub serde_json::Value);

impl RollbackDispositionJSON {
    /// Construct with output validation. Returns Err if value fails
    /// rollback_disposition_v1 validation.
    pub fn validated(value: serde_json::Value) -> Result<Self, RollbackDispositionValidationError> {
        validate_rollback_disposition_v1(&value)?;
        Ok(Self(value))
    }

    pub fn inner(&self) -> &serde_json::Value {
        &self.0
    }
}

#[Scalar(name = "RollbackDispositionJSON")]
impl ScalarType for RollbackDispositionJSON {
    fn parse(_value: Value) -> InputValueResult<Self> {
        // This scalar is output-only in the current P083 contract.
        // Input parsing is not required; return error if someone attempts it.
        Err(InputValueError::custom(
            "RollbackDispositionJSON is output-only in P083",
        ))
    }

    fn to_value(&self) -> Value {
        // Re-validate before serialization to catch any bypass of validated().
        // Per rollback_disposition_json_v1.output_validation_rule: invalid payloads must
        // not escape to callers; return Null and log rather than serializing invalid data.
        if validate_rollback_disposition_v1(&self.0).is_err() {
            tracing::error!(
                "RollbackDispositionJSON: invalid value reached to_value(); returning Null (bug: bypassed validated() constructor)"
            );
            return Value::Null;
        }
        async_graphql::Value::from_json(self.0.clone()).unwrap_or(Value::Null)
    }
}

/// Default rollback disposition returned when no run-specific disposition is available.
/// Per rollout_readback_api_parity_v1: rolloutContractRollbackDisposition is String! so
/// a valid non-null object is required even when no terminal check row exists.
fn default_rollback_disposition() -> RollbackDispositionJSON {
    RollbackDispositionJSON::validated(serde_json::json!({
        "schema_version": "rollback_disposition_v1",
        "mode": "not_applicable",
        "data_loss_risk": "none",
        "steps": []
    }))
    .expect("default rollback disposition is always valid")
}

/// P083 rollout contract readback type — rollout_readback_api_parity_v1 full field set.
///
/// Field names follow rollout_readback_api_parity_v1 with rollout_contract_* prefix;
/// async-graphql converts them to camelCase in the GraphQL schema
/// (rollout_contract_status → rolloutContractStatus).
///
/// Non-null fields match the approved SDL String! requirements from graphql_sdl.
/// Nullable fields (Option) map to SDL nullable types (no !).
#[derive(SimpleObject, Clone, Debug)]
pub struct GqlP083RolloutContractReadback {
    /// Always "rollout_contract_readback_p083_v1".
    pub schema_version: String,
    /// rollout_contract_status: pass / fail / waived / not_applicable. (SDL: String!)
    pub rollout_contract_status: String,
    /// rollout_contract_decision: release / hold / waive / not_applicable. (SDL: String!)
    pub rollout_contract_decision: String,
    /// rollout_contract_failure_reasons from the terminal check row.
    pub rollout_contract_failure_reasons: Vec<String>,
    /// rollout_contract_waiver_state: active / expired / none. (SDL: String!)
    pub rollout_contract_waiver_state: String,
    /// rollout_contract_waiver_expires_at: RFC3339 expiry or null. (SDL: nullable)
    pub rollout_contract_waiver_expires_at: Option<String>,
    /// rollout_contract_enforcement_mode: disabled / permissive / enforce. (SDL: String!)
    pub rollout_contract_enforcement_mode: String,
    /// rollout_contract_enforcement_mode_reason: human-readable reason string. (SDL: String!)
    pub rollout_contract_enforcement_mode_reason: String,
    /// rollout_contract_hold_conditions: list of active hold condition codes.
    pub rollout_contract_hold_conditions: Vec<String>,
    /// rollout_contract_rollback_disposition validated against rollback_disposition_v1.
    /// Defaults to a valid not_applicable disposition when no terminal check row exists.
    /// (SDL: RollbackDispositionJSON!)
    pub rollout_contract_rollback_disposition: RollbackDispositionJSON,
    /// rollout_contract_source_lane: graphql / mcp / run_report / release_receipt. (SDL: String!)
    pub rollout_contract_source_lane: String,
    /// rollout_contract_enabled_state: enabled / disabled. (SDL: String!)
    pub rollout_contract_enabled_state: String,
    /// rollout_contract_disabled_reason_code or null. (SDL: nullable)
    pub rollout_contract_disabled_reason_code: Option<String>,
    /// rollout_contract_action_id unique identifier for this readback row. (SDL: nullable)
    pub rollout_contract_action_id: Option<String>,
    /// rollout_contract_operator_message: human-readable decision summary. (SDL: String!)
    pub rollout_contract_operator_message: String,
    /// rollout_contract_projection_integrity: fresh / stale / tampered. (SDL: String!)
    pub rollout_contract_projection_integrity: String,
    /// rollout_contract_cutover_policy_revision. (SDL: String!)
    pub rollout_contract_cutover_policy_revision: String,
    /// rollout_contract_diagnostic_redaction state. (SDL: String!)
    pub rollout_contract_diagnostic_redaction: String,
    /// rollout_contract_next_steps: list of recommended action strings.
    pub rollout_contract_next_steps: Vec<String>,
    /// rollout_contract_shutdown_deadline_config_state: configured / not_configured. (SDL: String!)
    pub rollout_contract_shutdown_deadline_config_state: String,
    /// rollout_contract_command_lease_ttl_config_state: configured / not_configured. (SDL: String!)
    pub rollout_contract_command_lease_ttl_config_state: String,
    /// p083_rollback_ttl_expires_at: RFC3339 timestamp when the rollback TTL expires, or null.
    /// Null until a rollback is executed; thereafter set to the TTL expiry.
    pub p083_rollback_ttl_expires_at: Option<String>,
    /// p083_last_preflight_hash: SHA-256 hex of the last passing preflight check, or null.
    /// Null until the first preflight pass; used to detect in-flight enforcement-mode changes.
    pub p083_last_preflight_hash: Option<String>,
    /// p083_shutdown_queue_rank: [integer, null] — latest queue_rank for queued_no_signal
    /// receipts associated with this run, or null when no such receipt exists.
    pub p083_shutdown_queue_rank: Option<i64>,
    /// applied_migrations: P083 migration readback array per migration_plan_v1.
    /// Each element exposes logical_id, filename, sha256, depends_on, applied_at,
    /// schema_version, state, and verification_query_result for every P083 migration.
    /// Per MISSING-009 / rollout_readback_api_parity_v1.
    pub applied_migrations: Option<Json<Vec<serde_json::Value>>>,
    // Legacy shorthand fields preserved for existing clients during transition.
    /// Alias for rollout_contract_rollback_disposition.
    pub rollback_disposition: Option<RollbackDispositionJSON>,
    /// Alias for rollout_contract_enforcement_mode.
    pub enforcement_mode: Option<String>,
    /// Alias for rollout_contract_decision.
    pub contract_decision: Option<String>,
    /// Alias for rollout_contract_hold_conditions.
    pub hold_conditions: Vec<String>,
    /// Alias for rollout_contract_projection_integrity.
    pub projection_integrity: Option<String>,
}

impl GqlP083RolloutContractReadback {
    pub const SCHEMA_VERSION: &'static str = "rollout_contract_readback_p083_v1";

    /// Construct from a camelCase GraphQL-lane readback JSON.
    ///
    /// Returns Err when the rollback_disposition field fails rollback_disposition_v1 validation.
    /// Per rollback_disposition_json_v1.output_validation_rule: invalid outputs MUST be rejected
    /// before GraphQL serialization, not silently replaced with a default.
    ///
    /// `queue_rank` is loaded separately by the async resolver since the DB query
    /// cannot be run inside this sync constructor.
    pub fn from_readback_json(
        readback: &serde_json::Value,
        queue_rank: Option<i64>,
    ) -> anyhow::Result<Self> {
        let s = |k: &str| readback.get(k).and_then(|v| v.as_str()).map(str::to_string);
        let so = |k: &str, d: &str| s(k).unwrap_or_else(|| d.to_string());
        let sa = |k: &str| -> Vec<String> {
            readback.get(k).and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str()).map(str::to_string).collect())
                .unwrap_or_default()
        };
        let validated_disposition = match readback.get("rollbackDisposition").or_else(|| readback.get("rollback_disposition")) {
            None => default_rollback_disposition(),
            Some(inline) => RollbackDispositionJSON::validated(wrap_rollback_disposition_for_readback(inline)).map_err(|e| {
                db::metrics::record_p083_rollout_contract_lint("P083", "fail", Some("rollback_contract_invalid"));
                anyhow::anyhow!("P083 rollback_disposition_v1 output validation failed (rejected before GraphQL serialization): {e}")
            })?,
        };
        let (hold_conditions, enforcement_mode, contract_decision, projection_integrity) =
            (sa("holdConditions"), s("enforcementMode"), s("backendDecision"), s("projectionIntegrity"));
        Ok(GqlP083RolloutContractReadback {
            schema_version: Self::SCHEMA_VERSION.to_string(),
            rollout_contract_status: so("status", "not_applicable"),
            rollout_contract_decision: contract_decision.clone().unwrap_or_else(|| "not_applicable".into()),
            rollout_contract_failure_reasons: sa("failureReasons"),
            rollout_contract_waiver_state: so("waiverState", "none"),
            rollout_contract_waiver_expires_at: s("waiverExpiresAt"),
            rollout_contract_enforcement_mode: enforcement_mode.clone().unwrap_or_else(|| "disabled".into()),
            rollout_contract_enforcement_mode_reason: so("enforcementModeReason", "not_applicable"),
            rollout_contract_hold_conditions: hold_conditions.clone(),
            rollout_contract_rollback_disposition: validated_disposition.clone(),
            rollout_contract_source_lane: so("sourceLane", "not_applicable"),
            rollout_contract_enabled_state: so("enabledState", "disabled"),
            rollout_contract_disabled_reason_code: s("disabledReasonCode"),
            rollout_contract_action_id: s("actionId"),
            rollout_contract_operator_message: so("operatorMessage", "not_applicable"),
            rollout_contract_projection_integrity: projection_integrity.clone().unwrap_or_else(|| "not_applicable".into()),
            rollout_contract_cutover_policy_revision: so("cutoverPolicyRevision", "not_applicable"),
            rollout_contract_diagnostic_redaction: so("diagnosticRedaction", "not_applicable"),
            rollout_contract_next_steps: sa("nextSteps"),
            rollout_contract_shutdown_deadline_config_state: so("rollout_contract_shutdown_deadline_config_state", "not_configured"),
            rollout_contract_command_lease_ttl_config_state: so("rollout_contract_command_lease_ttl_config_state", "not_configured"),
            p083_rollback_ttl_expires_at: s("p083_rollback_ttl_expires_at"),
            p083_last_preflight_hash: s("p083_last_preflight_hash"),
            p083_shutdown_queue_rank: queue_rank,
            applied_migrations: None,
            rollback_disposition: Some(validated_disposition),
            enforcement_mode,
            contract_decision,
            hold_conditions,
            projection_integrity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value as Json};
    use RollbackDispositionValidationError as ErrKind;

    fn disp(mode: Json, risk: Json, steps: Json) -> Json {
        json!({ "schema_version": "rollback_disposition_v1", "mode": mode, "data_loss_risk": risk, "steps": steps })
    }
    fn valid_disp(mode: &str, steps: Json) -> Json { disp(json!(mode), json!("none"), steps) }

    #[test]
    fn valid_rollback_disposition_passes() {
        assert!(validate_rollback_disposition_v1(&valid_disp("feature_flag_disable_or_enforcement_mode_permissive", json!(["Move enforcement mode through an audited mutation."]))).is_ok());
    }
    #[test]
    fn missing_schema_version_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&json!({ "mode": "feature_flag_disable_or_enforcement_mode_permissive", "data_loss_risk": "none", "steps": [] })), Err(ErrKind::MissingField("schema_version"))));
    }
    #[test]
    fn wrong_schema_version_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&json!({ "schema_version": "rollback_disposition_v2", "mode": "test", "data_loss_risk": "none", "steps": [] })), Err(ErrKind::InvalidSchemaVersion)));
    }
    #[test]
    fn non_string_mode_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&disp(json!(42), json!("none"), json!([]))), Err(ErrKind::InvalidModeType)));
    }
    #[test]
    fn non_array_steps_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&disp(json!("test"), json!("none"), json!("not_an_array"))), Err(ErrKind::InvalidStepsType)));
    }
    #[test]
    fn missing_steps_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&json!({ "schema_version": "rollback_disposition_v1", "mode": "feature_flag_disable_or_enforcement_mode_permissive", "data_loss_risk": "none" })), Err(ErrKind::MissingField("steps"))));
    }
    #[test]
    fn invalid_data_loss_risk_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&disp(json!("test"), json!("extreme"), json!([]))), Err(ErrKind::InvalidDataLossRisk(_))));
    }
    #[test]
    fn numeric_data_loss_risk_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&disp(json!("test"), json!(0), json!([]))), Err(ErrKind::InvalidDataLossRiskType)));
    }
    #[test]
    fn null_data_loss_risk_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&disp(json!("test"), Json::Null, json!([]))), Err(ErrKind::InvalidDataLossRiskType)));
    }
    #[test]
    fn object_data_loss_risk_rejected() {
        assert!(matches!(validate_rollback_disposition_v1(&disp(json!("test"), json!({"level": "none"}), json!([]))), Err(ErrKind::InvalidDataLossRiskType)));
    }
    #[test]
    fn wrap_adds_schema_version_does_not_inject_steps() {
        let wrapped = wrap_rollback_disposition_for_readback(&json!({ "mode": "feature_flag_disable_or_enforcement_mode_permissive", "data_loss_risk": "none" }));
        assert_eq!(wrapped["schema_version"], "rollback_disposition_v1");
        assert!(wrapped.get("steps").is_none());
        assert!(validate_rollback_disposition_v1(&wrapped).is_err());
    }
    #[test]
    fn wrap_does_not_allow_inline_to_override_schema_version() {
        let wrapped = wrap_rollback_disposition_for_readback(&json!({ "schema_version": "malicious_v99", "mode": "test", "data_loss_risk": "none", "steps": [] }));
        assert_eq!(wrapped["schema_version"], "rollback_disposition_v1");
    }
    #[test]
    fn wrap_preserves_existing_steps() {
        let wrapped = wrap_rollback_disposition_for_readback(&json!({ "mode": "p083.rollback_execution_to_permissive_or_disabled", "data_loss_risk": "none", "steps": ["Call p083.rollback_execution with operator principal."] }));
        assert_eq!(wrapped["steps"].as_array().unwrap().len(), 1);
        assert!(validate_rollback_disposition_v1(&wrapped).is_ok());
    }
    #[test]
    fn rollback_disposition_json_validated_rejects_missing_field() {
        assert!(RollbackDispositionJSON::validated(json!({ "schema_version": "rollback_disposition_v1", "data_loss_risk": "none", "steps": [] })).is_err());
    }
    #[test]
    fn from_readback_json_rejects_invalid_disposition_not_fallback() {
        assert!(GqlP083RolloutContractReadback::from_readback_json(&json!({ "rollbackDisposition": { "mode": "some_mode", "data_loss_risk": "none" }, "status": "pass", "backendDecision": "release" }), None).is_err());
    }
    #[test]
    fn from_readback_json_succeeds_with_no_disposition_field() {
        let obj = GqlP083RolloutContractReadback::from_readback_json(&json!({ "status": "not_applicable", "backendDecision": "not_applicable" }), None).unwrap();
        assert_eq!(obj.rollout_contract_rollback_disposition.inner()["mode"], "not_applicable");
    }
    #[test]
    fn from_readback_json_succeeds_with_valid_disposition() {
        assert!(GqlP083RolloutContractReadback::from_readback_json(&json!({ "rollbackDisposition": { "mode": "p083.rollback_execution_to_permissive_or_disabled", "data_loss_risk": "none", "steps": ["Call p083RollbackExecution."] }, "status": "pass" }), None).is_ok());
    }
    #[test]
    fn extra_property_rejected_additional_properties_false() {
        let err = validate_rollback_disposition_v1(&json!({ "schema_version": "rollback_disposition_v1", "mode": "p083.rollback_execution_to_permissive_or_disabled", "data_loss_risk": "none", "steps": [], "extra_diagnostic": "leaked field" })).unwrap_err();
        assert!(matches!(err, ErrKind::ExtraProperty(ref k) if k == "extra_diagnostic"));
    }
    #[test]
    fn wrap_strips_extra_properties_before_validation() {
        let wrapped = wrap_rollback_disposition_for_readback(&json!({ "mode": "p083.rollback_execution_to_permissive_or_disabled", "data_loss_risk": "none", "steps": ["Step"], "extra_field": "should be stripped" }));
        assert!(wrapped.get("extra_field").is_none());
        assert!(validate_rollback_disposition_v1(&wrapped).is_ok());
    }
}

/// P083: Identity-ambiguous provider session awaiting manual identity verification.
/// Returned by p083IdentityHoldSessions query per manual_process_identity_check_ui_v1.
#[derive(SimpleObject, Clone, Debug)]
pub struct GqlP083IdentityHoldSession {
    pub provider_session_id: String,
    pub provider_name: String,
    pub cancellation_epoch: Option<i64>,
    pub last_seen_pid: Option<i64>,
    pub process_start_identity_hash: Option<String>,
    pub live_probe_status: String,
    pub live_probe_detail: String,
    pub latest_receipt_id: Option<String>,
    pub reason_detail: Option<String>,
}

macro_rules! p083_payload {
    ($success_gql:literal => $success:ident, $payload_gql:literal => $payload:ident { $($field:ident : $ty:ty),+ $(,)? }) => {
        #[derive(SimpleObject, Clone, Debug)]
        #[graphql(name = $success_gql)]
        pub struct $success { $(pub $field: $ty,)+ }

        #[derive(Union, Clone, Debug)]
        #[graphql(name = $payload_gql)]
        pub enum $payload {
            Success($success),
            Denial(DenialPayload),
        }
    };
}

macro_rules! p083_str_enum {
    ($gql_name:literal => $ty:ident { $($var:ident => $s:literal),+ $(,)? }) => {
        #[derive(Enum, Copy, Clone, Eq, PartialEq, Debug)]
        #[graphql(name = $gql_name, rename_items = "snake_case")]
        pub enum $ty { $($var,)+ }

        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$var => $s,)+ }
            }
        }
    };
}

p083_payload!("ProviderSessionShutdownSuccess" => GqlP083ProviderSessionShutdownSuccess, "ProviderSessionShutdownPayload" => GqlP083ProviderSessionShutdownPayload {
    scheduled: bool, provider_session_id: String, cancellation_epoch: i64,
    journal_id: String, request_id: String, operator_next_step_code: Option<String>,
});
p083_payload!("RunsCancelSuccess" => GqlRunsCancelSuccess, "RunsCancelPayload" => GqlRunsCancelPayload {
    run_id: String, cancellation_epoch: Option<i64>, journal_id: String, request_id: String,
});
p083_payload!("StagesRetrySuccess" => GqlStagesRetrySuccess, "StagesRetryPayload" => GqlStagesRetryPayload {
    stage_execution_id: String, stage_id: String, journal_id: String, request_id: String,
});
p083_payload!("SideEffectsForceReconcileSuccess" => GqlSideEffectsForceReconcileSuccess, "SideEffectsForceReconcilePayload" => GqlSideEffectsForceReconcilePayload {
    side_effect_id: String, journal_id: String, request_id: String,
});

p083_str_enum!("P083RollbackTargetMode" => GqlP083RollbackTargetMode {
    Permissive => "permissive", Disabled => "disabled",
});
p083_str_enum!("P083EnforcementMode" => GqlP083EnforcementMode {
    Disabled => "disabled", Permissive => "permissive", Enforce => "enforce",
});

p083_payload!("P083RollbackExecutionSuccess" => GqlP083RollbackExecutionSuccess, "P083RollbackExecutionPayload" => GqlP083RollbackExecutionPayload {
    committed: bool, target_enforcement_mode: String, journal_id: String, request_id: String,
});
p083_payload!("P083SetEnforcementModeSuccess" => GqlP083SetEnforcementModeSuccess, "P083SetEnforcementModePayload" => GqlP083SetEnforcementModePayload {
    committed: bool, enforcement_mode: String, journal_id: String, request_id: String,
});
p083_payload!("RunsRetrySuccess" => GqlRetryRunSuccess, "RunsRetryPayload" => GqlRetryRunPayload {
    queued: bool, run_id: String, journal_id: String, request_id: String,
});
p083_payload!("P083MarkProcessAbsentSuccess" => GqlP083MarkProcessAbsentSuccess, "P083MarkProcessAbsentPayload" => GqlP083MarkProcessAbsentPayload {
    marked_absent: bool, provider_session_id: String, cancellation_epoch: i64, journal_id: String, request_id: String,
});

/// P083: GraphQL readback row for a cancel_late_output_overflow latch.
/// Per post_cancel_late_output_contract_v1.readback_fields.
#[derive(SimpleObject, Clone, Debug)]
pub struct GqlP083CancelLateOutputOverflowRow {
    pub overflow_id: String,
    pub scope: String,
    pub run_id: Option<String>,
    pub provider_session_id: Option<String>,
    pub cancellation_epoch: i64,
    pub overflow_kind: String,
    pub dropped_message_count: i64,
    pub dropped_byte_count: i64,
    pub quarantine_uri: Option<String>,
    pub reservation_release_state: String,
    /// true = active projections cannot be mutated by quarantined late output.
    pub projection_mutation_blocked: bool,
    pub normalized_run_id: String,
    pub normalized_provider_session_id: String,
    pub latched_at: String,
}

impl From<db::repos::cancel_late_output_overflow::CancelLateOutputOverflowRow>
    for GqlP083CancelLateOutputOverflowRow
{
    fn from(r: db::repos::cancel_late_output_overflow::CancelLateOutputOverflowRow) -> Self {
        Self {
            overflow_id: r.overflow_id,
            scope: r.scope,
            run_id: r.run_id,
            provider_session_id: r.provider_session_id,
            cancellation_epoch: r.cancellation_epoch,
            overflow_kind: r.overflow_kind,
            dropped_message_count: r.dropped_message_count,
            dropped_byte_count: r.dropped_byte_count,
            quarantine_uri: r.quarantine_uri,
            reservation_release_state: r.reservation_release_state,
            projection_mutation_blocked: r.projection_mutation_blocked,
            normalized_run_id: r.normalized_run_id,
            normalized_provider_session_id: r.normalized_provider_session_id,
            latched_at: r.latched_at,
        }
    }
}
