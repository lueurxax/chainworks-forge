//! P082 recovery/retry state-machine matrix: shared reason-code constants,
//! readback schema types, and envelope parsing. Reason codes are append-only.
use serde_json::{json, Map, Value};

pub const STANDARD_STARTUP_GRACE_SECONDS: i64 = 3 * 60;
pub const XCODE_STARTUP_GRACE_SECONDS: i64 = 12 * 60;
pub const XCODE_STARTUP_GRACE_WARN_SECONDS: u64 = 12 * 60;
pub const XCODE_STARTUP_GRACE_CRITICAL_SECONDS: u64 = 15 * 60;

macro_rules! const_table {
    ($vis:vis $table:ident; $($name:ident = $val:expr),* $(,)?) => {
        $($vis const $name: &str = $val;)*
        $vis const $table: &[&str] = &[$($name),*];
    };
}

const_table! {
    pub ALL_REASON_CODES;
    REASON_RESUME_CLAIM_STATUS = "resume_claim_status",
    REASON_STARTUP_REQUEUE_ONCE = "startup_requeue_once",
    REASON_STARTUP_REQUEUE_EXHAUSTED = "startup_requeue_exhausted",
    REASON_INVALID_STAGE_FOR_RETRY = "invalid_stage_for_retry",
    REASON_IGNORED_LATE_OUTPUTS = "ignored_late_outputs",
    REASON_DUPLICATE_OWNER_REPAIRED = "duplicate_owner_repaired",
    REASON_STARTUP_STALLED = "startup_stalled",
    REASON_STALE_REPAIRED = "stale_repaired",
    REASON_NEEDS_EFFECT_RECONCILIATION = "needs_effect_reconciliation",
    REASON_REQUIRES_EFFECT_RECONCILIATION = "requires_effect_reconciliation",
    REASON_VALID_IDENTIFIER_GUIDANCE = "valid_identifier_guidance",
    REASON_APPROVAL_PENDING_OPERATOR_ACTION_REQUIRED = "approval_pending_operator_action_required",
    REASON_DUPLICATE_MEDIATION_OWNER_REJECTED = "duplicate_mediation_owner_rejected",
    REASON_CANCEL_ACTIVE_STAGE_REQUESTED = "cancel_active_stage_requested",
    REASON_CANCEL_PENDING_APPROVAL_PRESERVED = "cancel_pending_approval_preserved",
    REASON_CANCEL_PENDING_APPROVAL_EXPIRED = "cancel_pending_approval_expired",
    REASON_CANCEL_SIDE_EFFECT_RECONCILIATION_REQUIRED = "cancel_side_effect_reconciliation_required",
    REASON_CANCEL_STARTUP_REPAIR_CONVERGED = "cancel_startup_repair_converged",
    REASON_CANCELLED_PROVIDER_LATE_OUTPUT_IGNORED = "cancelled_provider_late_output_ignored",
    REASON_REPAIR_CRASH_RESUME_IDEMPOTENT = "repair_crash_resume_idempotent",
}

pub const VALID_SCENARIO_STATUSES: &[&str] = &[
    "repaired",
    "rejected",
    "held",
    "pending",
    "cancelled",
    "not_applicable",
];
pub const VALID_RECOVERY_DECISIONS: &[&str] = &[
    "retry",
    "wait",
    "reconcile_side_effects",
    "operator_approval_required",
    "inspect_duplicate_owner",
    "cancel",
    "no_mutation",
];
pub const VALID_PROJECTION_INTEGRITIES: &[&str] =
    &["valid", "stale", "tamper_detected", "unavailable"];

pub const SCHEMA_READBACK_V1: &str = "p082_recovery_matrix_readback_v1";
pub const SCHEMA_REJECTED_COMMAND_ERROR_V1: &str = "p082_rejected_command_error_v1";
pub const SCHEMA_RETRY_IDENTIFIER_GUIDANCE_V1: &str = "p082_retry_identifier_guidance_v1";
pub const SCHEMA_LATE_OUTPUT_SETTLEMENT_V1: &str = "p082_late_output_settlement_v1";
pub const SCHEMA_STARTUP_REPAIR_SUMMARY_V1: &str = "p082_startup_repair_summary_v1";

pub const SCENARIO_IDS: &[&str] = &[
    "P082-R01", "P082-R02", "P082-R03", "P082-R04", "P082-R05", "P082-R06", "P082-R07", "P082-R08",
    "P082-R09", "P082-R10", "P082-R11", "P082-R12", "P082-R13", "P082-R14", "P082-R15", "P082-R16",
    "P082-R17",
];

pub fn parse_command_journal_error_envelope(error: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(error).ok()?;
    if v.get("schema_version")?.as_str()? != SCHEMA_REJECTED_COMMAND_ERROR_V1
        || !ALL_REASON_CODES.contains(&v.get("reason_code")?.as_str()?)
    {
        return None;
    }
    for key in ["command_type", "operator_safe_summary", "redaction"] {
        v.get(key)?.as_str()?;
    }
    let rb = v.get("p082_recovery_matrix_readback")?;
    (!rb.is_null() && validate_readback_v1_shape(rb)).then_some(v)
}

fn sanitize_p082_json(value: Value) -> (Value, bool) {
    match value {
        Value::String(raw) => {
            let sanitized = crate::error_sanitizer::sanitize_error_for_storage(&raw, 2048);
            let changed = sanitized != raw;
            (Value::String(sanitized), changed)
        }
        Value::Array(items) => {
            let mut changed = false;
            let items = items
                .into_iter()
                .map(|i| {
                    let (s, c) = sanitize_p082_json(i);
                    changed |= c;
                    s
                })
                .collect();
            (Value::Array(items), changed)
        }
        Value::Object(map) => {
            let mut changed = false;
            let mut out: Map<String, Value> = map
                .into_iter()
                .map(|(k, v)| {
                    let (s, c) = sanitize_p082_json(v);
                    changed |= c;
                    (k, s)
                })
                .collect();
            if changed && out.get("diagnostic_redaction").and_then(Value::as_str) == Some("none") {
                out.insert(
                    "diagnostic_redaction".into(),
                    Value::String("partial".into()),
                );
            }
            (Value::Object(out), changed)
        }
        other => (other, false),
    }
}

pub fn build_rejected_command_error_envelope(
    reason_code: &str,
    command_type: &str,
    operator_safe_summary: &str,
    readback: Value,
) -> String {
    let reason_code = if ALL_REASON_CODES.contains(&reason_code) {
        reason_code
    } else {
        REASON_RESUME_CLAIM_STATUS
    };
    let (readback, _) = sanitize_p082_json(readback);
    let readback = if validate_readback_v1_shape(&readback) {
        readback
    } else {
        Value::Null
    };
    json!({
        "schema_version": SCHEMA_REJECTED_COMMAND_ERROR_V1,
        "reason_code": reason_code,
        "command_type": crate::error_sanitizer::sanitize_error_for_storage(command_type, 128),
        "redaction": "partial",
        "operator_safe_summary": crate::error_sanitizer::sanitize_error_for_storage(operator_safe_summary, 2048),
        "p082_recovery_matrix_readback": readback,
    })
    .to_string()
}

fn patch_readback_object(readback: Value, patch: impl FnOnce(&mut Map<String, Value>)) -> Value {
    match readback {
        Value::Object(mut m) => {
            if !m
                .get("schema_version")
                .and_then(Value::as_str)
                .is_some_and(|s| s.ends_with("_VALIDATION_ERROR"))
            {
                patch(&mut m);
            }
            Value::Object(m)
        }
        other => other,
    }
}

pub fn set_readback_side_effect_hold(
    readback: Value,
    blocking_status: &str,
    operator_message: &str,
) -> Value {
    patch_readback_object(readback, |m| {
        m.insert(
            "recovery_side_effect_blocking_status".into(),
            json!(blocking_status),
        );
        m.insert("recovery_operator_message".into(), json!(operator_message));
    })
}

pub fn build_retry_identifier_guidance(
    command: &str,
    provided_identifier: &str,
    provided_identifier_kind: &str,
    expected_identifier_kind: &str,
    valid_identifier_examples: &[&str],
) -> Value {
    json!({
        "schema_version": SCHEMA_RETRY_IDENTIFIER_GUIDANCE_V1, "command": command,
        "provided_identifier": provided_identifier,
        "provided_identifier_kind": provided_identifier_kind,
        "expected_identifier_kind": expected_identifier_kind,
        "valid_identifier_examples": valid_identifier_examples, "no_mutation": true,
    })
}

pub fn set_readback_identifier_guidance(readback: Value, guidance: Value) -> Value {
    patch_readback_object(readback, |m| {
        m.insert("recovery_retry_identifier_guidance".into(), guidance);
    })
}

#[allow(clippy::too_many_arguments)]
pub fn build_late_output_settlement(
    source_agent_execution_id: &str,
    source_work_item_id: &str,
    source_session_generation_id: &str,
    active_session_generation_id: &str,
    claim_state: &str,
    output_settlement: &str,
    ignored_late_output_count: i64,
    source_work_item_terminal_status: &str,
    cancelled_provider_session: bool,
) -> Value {
    json!({
        "schema_version": SCHEMA_LATE_OUTPUT_SETTLEMENT_V1,
        "source_agent_execution_id": source_agent_execution_id,
        "source_work_item_id": source_work_item_id,
        "source_session_generation_id": source_session_generation_id,
        "active_session_generation_id": active_session_generation_id,
        "claim_state": claim_state, "output_settlement": output_settlement,
        "ignored_late_output_count": ignored_late_output_count,
        "source_work_item_terminal_status": source_work_item_terminal_status,
        "active_projection_changed": false,
        "cancelled_provider_session": cancelled_provider_session,
    })
}

pub fn set_readback_late_output_settlement(readback: Value, settlement: Value) -> Value {
    patch_readback_object(readback, |m| {
        m.insert("recovery_late_output_settlement".into(), settlement);
    })
}

#[allow(clippy::too_many_arguments)]
pub fn build_startup_repair_summary(
    startup_repair_id: &str,
    source_work_item_id: &str,
    source_command_journal_id: &str,
    requeue_generation: i64,
    max_requeue_generation: i64,
    replayed: bool,
    stale_after_ms: i64,
    stale_cutoff: &str,
    xcode_required: bool,
    next_retry_or_backoff_time: Option<&str>,
    backpressure_scope: &str,
) -> Value {
    json!({
        "schema_version": SCHEMA_STARTUP_REPAIR_SUMMARY_V1,
        "startup_repair_id": startup_repair_id, "source_work_item_id": source_work_item_id,
        "source_command_journal_id": source_command_journal_id,
        "requeue_generation": requeue_generation,
        "max_requeue_generation": max_requeue_generation, "replayed": replayed,
        "stale_after_ms": stale_after_ms, "stale_cutoff": stale_cutoff,
        "xcode_required": xcode_required, "next_retry_or_backoff_time": next_retry_or_backoff_time,
        "backpressure_scope": backpressure_scope,
    })
}

pub fn set_readback_startup_repair(
    readback: Value,
    summary: Value,
    operator_message: Option<&str>,
) -> Value {
    patch_readback_object(readback, |m| {
        m.insert("recovery_startup_repair_summary".into(), summary);
        if let Some(msg) = operator_message {
            m.insert("recovery_operator_message".into(), json!(msg));
        }
    })
}

fn validation_error_sentinel(error: String) -> Value {
    json!({"schema_version": "p082_recovery_matrix_readback_v1_VALIDATION_ERROR", "error": error})
}

#[allow(clippy::too_many_arguments)]
pub fn build_readback_v1(
    scenario_id: &str,
    scenario_status: &str,
    recovery_decision: &str,
    recovery_reason_code: &str,
    recovery_next_action: &str,
    source_table: &str,
    source_repository: &str,
    source_identifier: &str,
    source_json_key: Option<&str>,
    recovery_projection_integrity: &str,
    updated_at: &str,
) -> Value {
    for (val, allowed, label) in [
        (
            scenario_status,
            VALID_SCENARIO_STATUSES,
            "invalid scenario_status",
        ),
        (
            recovery_decision,
            VALID_RECOVERY_DECISIONS,
            "invalid recovery_decision",
        ),
        (
            recovery_projection_integrity,
            VALID_PROJECTION_INTEGRITIES,
            "invalid recovery_projection_integrity",
        ),
    ] {
        if !allowed.contains(&val) {
            return validation_error_sentinel(format!("{label} '{val}'"));
        }
    }
    if scenario_status != "not_applicable" && recovery_next_action.is_empty() {
        return validation_error_sentinel(format!(
            "recovery_next_action must be non-empty for scenario_status '{scenario_status}'"
        ));
    }
    if !ALL_REASON_CODES.contains(&recovery_reason_code) {
        return validation_error_sentinel(format!("unknown reason_code '{recovery_reason_code}'"));
    }
    json!({
        "schema_version": SCHEMA_READBACK_V1, "scenario_id": scenario_id,
        "scenario_status": scenario_status, "recovery_decision": recovery_decision,
        "recovery_reason_code": recovery_reason_code, "recovery_next_action": recovery_next_action,
        "recovery_hold_conditions": [], "recovery_side_effect_blocking_status": null,
        "recovery_retry_identifier_guidance": null, "recovery_late_output_settlement": null,
        "recovery_startup_repair_summary": null, "recovery_operator_message": null,
        "recovery_projection_integrity": recovery_projection_integrity,
        "source_table": source_table, "source_repository": source_repository,
        "source_identifier": source_identifier, "source_json_key": source_json_key,
        "updated_at": updated_at, "diagnostic_redaction": "none",
    })
}

const VALID_DIAGNOSTIC_REDACTIONS: &[&str] = &["none", "partial", "full"];
const_table! {
    APPROVED_JSON_SOURCE_KEYS;
    SOURCE_KEY_COMMAND_JOURNAL_ERROR = "command_journal.error.p082_recovery_matrix_readback",
    SOURCE_KEY_STARTUP_REPAIRS_NOTES = "startup_repairs.notes.p082_recovery_matrix_readback",
    SOURCE_KEY_WORK_ITEMS_STARTUP_RECOVERY = "work_items.payload_json.p061_startup_recovery",
    SOURCE_KEY_STAGE_EXECUTIONS_RECOVERY_SNAPSHOT = "stage_executions.recovery_snapshot_json.p082_recovery_matrix_readback",
    SOURCE_KEY_RUNS_CANCELLATION_SETTLEMENT_LOG = "runs.cancellation_settlement_log.p082_recovery_matrix_readback",
    SOURCE_KEY_RETRY_PAYLOAD_RECOVERY_EVENTS_DIAGNOSTIC = "retry_payload_recovery_events.diagnostic_json.p082_recovery_matrix_readback",
    SOURCE_KEY_SESSION_EVENTS_DETAILS = "session_events.details_json.p082_recovery_matrix_readback",
    SOURCE_KEY_LEAD_CONFLICT_MEDIATIONS_VALIDATION_ERRORS = "lead_conflict_mediations.validation_errors_json.p082_recovery_matrix_readback",
    SOURCE_KEY_WORKFLOW_CONFLICTS_RECORD = "workflow_conflicts.record_json.p082_recovery_matrix_readback",
}
const VALID_IDENTIFIER_KINDS: &[&str] = &[
    "workflow_stage_id",
    "stage_execution_uuid",
    "retry_authority_id",
    "work_item_id",
];
const VALID_PROVIDED_IDENTIFIER_KINDS: &[&str] = &[
    "workflow_stage_id",
    "stage_execution_uuid",
    "retry_authority_id",
    "work_item_id",
    "unknown",
];
const VALID_LATE_OUTPUT_CLAIM_STATES: &[&str] = &["superseded", "closed", "ignored"];
const VALID_LATE_OUTPUT_SETTLEMENTS: &[&str] = &["ignored", "quarantined"];
const VALID_LATE_OUTPUT_TERMINAL_STATUSES: &[&str] = &["completed", "failed"];
const REQUIRED_READBACK_V1_FIELDS: &[&str] = &[
    "schema_version",
    "scenario_id",
    "scenario_status",
    "recovery_decision",
    "recovery_reason_code",
    "recovery_next_action",
    "recovery_hold_conditions",
    "recovery_side_effect_blocking_status",
    "recovery_retry_identifier_guidance",
    "recovery_late_output_settlement",
    "recovery_startup_repair_summary",
    "recovery_operator_message",
    "recovery_projection_integrity",
    "source_table",
    "source_repository",
    "source_identifier",
    "source_json_key",
    "updated_at",
    "diagnostic_redaction",
];

fn obj_str<'a>(o: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    o.get(k).and_then(Value::as_str)
}
fn obj_str_in<'a>(o: &'a Map<String, Value>, k: &str, allowed: &[&str]) -> Option<&'a str> {
    obj_str(o, k).filter(|v| allowed.contains(v))
}
fn obj_req_str(o: &Map<String, Value>, k: &str) -> bool {
    obj_str(o, k).is_some_and(|v| !v.is_empty())
}
fn obj_str_or_null(o: &Map<String, Value>, k: &str) -> bool {
    o.get(k)
        .is_some_and(|v| v.is_null() || v.as_str().is_some())
}
fn obj_str_arr(o: &Map<String, Value>, k: &str) -> bool {
    o.get(k)
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().all(|i| i.as_str().is_some()))
}
fn obj_i64(o: &Map<String, Value>, k: &str) -> Option<i64> {
    o.get(k).and_then(Value::as_i64)
}
fn obj_bool(o: &Map<String, Value>, k: &str) -> Option<bool> {
    o.get(k).and_then(Value::as_bool)
}

fn allowed_json_source_keys(
    scenario_id: &str,
    reason_code: &str,
    integrity: &str,
) -> Option<&'static [&'static str]> {
    match scenario_id {
        "P082-R01" | "P082-R15" | "P082-R16" => Some(&[SOURCE_KEY_STARTUP_REPAIRS_NOTES]),
        "P082-R02" if reason_code == REASON_RESUME_CLAIM_STATUS && integrity == "unavailable" => {
            None
        }
        "P082-R02" | "P082-R07" | "P082-R08" => Some(&[SOURCE_KEY_COMMAND_JOURNAL_ERROR]),
        "P082-R03" | "P082-R17" => Some(&[
            SOURCE_KEY_STAGE_EXECUTIONS_RECOVERY_SNAPSHOT,
            SOURCE_KEY_SESSION_EVENTS_DETAILS,
        ]),
        "P082-R04" => Some(&[SOURCE_KEY_SESSION_EVENTS_DETAILS]),
        "P082-R05" => Some(&[SOURCE_KEY_WORK_ITEMS_STARTUP_RECOVERY]),
        "P082-R06" => Some(&[
            SOURCE_KEY_WORK_ITEMS_STARTUP_RECOVERY,
            SOURCE_KEY_STARTUP_REPAIRS_NOTES,
        ]),
        "P082-R09" => Some(&[SOURCE_KEY_STAGE_EXECUTIONS_RECOVERY_SNAPSHOT]),
        "P082-R10" => Some(&[SOURCE_KEY_LEAD_CONFLICT_MEDIATIONS_VALIDATION_ERRORS]),
        "P082-R11" | "P082-R12" | "P082-R13" | "P082-R14" => {
            Some(&[SOURCE_KEY_RUNS_CANCELLATION_SETTLEMENT_LOG])
        }
        _ => None,
    }
}

fn validate_source_json_key(
    scenario_id: &str,
    reason_code: &str,
    integrity: &str,
    value: &Value,
) -> bool {
    let actual = match value {
        Value::Null => None,
        Value::String(s) => Some(s.as_str()),
        _ => return false,
    };
    if actual.is_some_and(|a| !APPROVED_JSON_SOURCE_KEYS.contains(&a)) {
        return false;
    }
    match allowed_json_source_keys(scenario_id, reason_code, integrity) {
        Some(expected) => actual.is_some_and(|a| expected.contains(&a)),
        None => actual.is_none(),
    }
}

fn validate_sub_obj(
    value: &Value,
    schema: &str,
    check: impl FnOnce(&Map<String, Value>) -> bool,
) -> bool {
    value.is_null()
        || value
            .as_object()
            .is_some_and(|o| obj_str(o, "schema_version") == Some(schema) && check(o))
}

fn validate_retry_identifier_guidance(value: &Value) -> bool {
    validate_sub_obj(value, SCHEMA_RETRY_IDENTIFIER_GUIDANCE_V1, |o| {
        ["command", "provided_identifier"]
            .iter()
            .all(|f| obj_req_str(o, f))
            && obj_str_in(
                o,
                "provided_identifier_kind",
                VALID_PROVIDED_IDENTIFIER_KINDS,
            )
            .is_some()
            && obj_str_in(o, "expected_identifier_kind", VALID_IDENTIFIER_KINDS).is_some()
            && obj_str_arr(o, "valid_identifier_examples")
            && o.get("valid_identifier_examples")
                .and_then(Value::as_array)
                .is_some_and(|v| !v.is_empty())
            && obj_bool(o, "no_mutation") == Some(true)
    })
}

fn validate_late_output_settlement(value: &Value) -> bool {
    validate_sub_obj(value, SCHEMA_LATE_OUTPUT_SETTLEMENT_V1, |o| {
        [
            "source_agent_execution_id",
            "source_work_item_id",
            "source_session_generation_id",
            "active_session_generation_id",
        ]
        .iter()
        .all(|f| obj_req_str(o, f))
            && obj_str_in(o, "claim_state", VALID_LATE_OUTPUT_CLAIM_STATES).is_some()
            && obj_str_in(o, "output_settlement", VALID_LATE_OUTPUT_SETTLEMENTS).is_some()
            && obj_i64(o, "ignored_late_output_count").is_some()
            && obj_str_in(
                o,
                "source_work_item_terminal_status",
                VALID_LATE_OUTPUT_TERMINAL_STATUSES,
            )
            .is_some()
            && obj_bool(o, "active_projection_changed") == Some(false)
            && obj_bool(o, "cancelled_provider_session").is_some()
    })
}

fn validate_startup_repair_summary(value: &Value) -> bool {
    validate_sub_obj(value, SCHEMA_STARTUP_REPAIR_SUMMARY_V1, |o| {
        [
            "startup_repair_id",
            "source_work_item_id",
            "source_command_journal_id",
            "stale_cutoff",
            "backpressure_scope",
        ]
        .iter()
        .all(|f| obj_req_str(o, f))
            && [
                "requeue_generation",
                "max_requeue_generation",
                "stale_after_ms",
            ]
            .iter()
            .all(|f| obj_i64(o, f).is_some())
            && obj_i64(o, "max_requeue_generation") == Some(1)
            && ["replayed", "xcode_required"]
                .iter()
                .all(|f| obj_bool(o, f).is_some())
            && obj_str_or_null(o, "next_retry_or_backoff_time")
    })
}

fn validate_subcontract<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    required: bool,
    validator: fn(&Value) -> bool,
) -> Option<&'a Value> {
    let value = obj.get(key)?;
    let ok = if value.is_null() {
        !required
    } else {
        required && validator(value)
    };
    ok.then_some(value)
}

pub fn validate_readback_v1_shape(rb: &Value) -> bool {
    let Some(obj) = rb.as_object() else {
        return false;
    };
    if !REQUIRED_READBACK_V1_FIELDS
        .iter()
        .all(|f| obj.contains_key(*f))
        || obj_str(obj, "schema_version") != Some(SCHEMA_READBACK_V1)
    {
        return false;
    }
    let (Some(scenario_id), Some(status), Some(_), Some(reason_code), Some(integrity)) = (
        obj_str_in(obj, "scenario_id", SCENARIO_IDS),
        obj_str_in(obj, "scenario_status", VALID_SCENARIO_STATUSES),
        obj_str_in(obj, "recovery_decision", VALID_RECOVERY_DECISIONS),
        obj_str_in(obj, "recovery_reason_code", ALL_REASON_CODES),
        obj_str_in(
            obj,
            "recovery_projection_integrity",
            VALID_PROJECTION_INTEGRITIES,
        ),
    ) else {
        return false;
    };
    let next_action_ok = obj_str(obj, "recovery_next_action")
        .is_some_and(|s| status == "not_applicable" || !s.is_empty());
    if !next_action_ok
        || !obj_str_arr(obj, "recovery_hold_conditions")
        || !obj_str_or_null(obj, "recovery_side_effect_blocking_status")
        || !obj_str_or_null(obj, "recovery_operator_message")
    {
        return false;
    }
    let allows_se = matches!(scenario_id, "P082-R07" | "P082-R13");
    let se_status = obj
        .get("recovery_side_effect_blocking_status")
        .unwrap_or(&Value::Null);
    if (!allows_se && !se_status.is_null())
        || (allows_se && status == "held" && se_status.as_str().is_none_or(str::is_empty))
    {
        return false;
    }
    if validate_subcontract(
        obj,
        "recovery_retry_identifier_guidance",
        scenario_id == "P082-R08",
        validate_retry_identifier_guidance,
    )
    .is_none()
        || validate_subcontract(
            obj,
            "recovery_late_output_settlement",
            matches!(scenario_id, "P082-R03" | "P082-R17"),
            validate_late_output_settlement,
        )
        .is_none()
    {
        return false;
    }
    let Some(startup_summary) = validate_subcontract(
        obj,
        "recovery_startup_repair_summary",
        matches!(
            scenario_id,
            "P082-R01" | "P082-R05" | "P082-R14" | "P082-R15" | "P082-R16"
        ),
        validate_startup_repair_summary,
    ) else {
        return false;
    };
    let xcode_grace = scenario_id == "P082-R05"
        && startup_summary
            .as_object()
            .and_then(|s| obj_bool(s, "xcode_required"))
            == Some(true);
    if ((status == "held"
        && matches!(
            scenario_id,
            "P082-R05" | "P082-R07" | "P082-R13" | "P082-R16"
        ))
        || xcode_grace)
        && obj_str(obj, "recovery_operator_message").is_none_or(str::is_empty)
    {
        return false;
    }
    ["source_table", "source_repository", "source_identifier"]
        .iter()
        .all(|k| obj_str(obj, k).is_some())
        && obj_str(obj, "updated_at")
            .is_some_and(|u| chrono::DateTime::parse_from_rfc3339(u).is_ok())
        && obj
            .get("source_json_key")
            .is_some_and(|k| validate_source_json_key(scenario_id, reason_code, integrity, k))
        && obj_str_in(obj, "diagnostic_redaction", VALID_DIAGNOSTIC_REDACTIONS).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-05-21T00:00:00Z";

    fn ok(v: &Value) -> bool {
        validate_readback_v1_shape(v)
    }
    fn with_field(mut v: Value, k: &str, val: Value) -> Value {
        v[k] = val;
        v
    }
    fn startup_summary() -> Value {
        build_startup_repair_summary(
            "p082-requeue:cj-001:wi-001:1",
            "wi-001",
            "cj-001",
            1,
            1,
            false,
            60_000,
            NOW,
            false,
            None,
            "global",
        )
    }
    fn late_output(cancelled: bool) -> Value {
        let claim = if cancelled { "closed" } else { "superseded" };
        build_late_output_settlement(
            "ae-001",
            "wi-001",
            "sg-old",
            "sg-active",
            claim,
            "ignored",
            1,
            "completed",
            cancelled,
        )
    }
    fn guidance() -> Value {
        build_retry_identifier_guidance(
            "RetryAgentExecution",
            "stage-abc-wrong-kind",
            "stage_execution_uuid",
            "stage_execution_uuid",
            &["stage-exec-001"],
        )
    }
    fn rb(id: &str, status: &str, dec: &str, reason: &str, key: Option<&str>) -> Value {
        build_readback_v1(
            id, status, dec, reason, "Action.", "tbl", "repo", "id-001", key, "valid", NOW,
        )
    }
    fn r01_base(key: Option<&str>, ts: &str) -> Value {
        build_readback_v1(
            "P082-R01",
            "repaired",
            "retry",
            REASON_STARTUP_REQUEUE_ONCE,
            "Startup requeue scheduled.",
            "tbl",
            "repo",
            "id-001",
            key,
            "valid",
            ts,
        )
    }
    fn r01_valid() -> Value {
        set_readback_startup_repair(
            r01_base(Some(SOURCE_KEY_STARTUP_REPAIRS_NOTES), NOW),
            startup_summary(),
            None,
        )
    }
    fn r02_valid(reason: &str) -> Value {
        rb(
            "P082-R02",
            "rejected",
            "no_mutation",
            reason,
            Some(SOURCE_KEY_COMMAND_JOURNAL_ERROR),
        )
    }
    fn r17_base() -> Value {
        rb(
            "P082-R17",
            "repaired",
            "no_mutation",
            REASON_CANCELLED_PROVIDER_LATE_OUTPUT_IGNORED,
            Some(SOURCE_KEY_STAGE_EXECUTIONS_RECOVERY_SNAPSHOT),
        )
    }
    fn r08_base() -> Value {
        rb(
            "P082-R08",
            "rejected",
            "no_mutation",
            REASON_VALID_IDENTIFIER_GUIDANCE,
            Some(SOURCE_KEY_COMMAND_JOURNAL_ERROR),
        )
    }
    fn parse_env(reason: &str, cmd: &str, readback: Value) -> Option<Value> {
        parse_command_journal_error_envelope(
            &json!({
                "schema_version": SCHEMA_REJECTED_COMMAND_ERROR_V1, "reason_code": reason,
                "command_type": cmd, "redaction": "none", "operator_safe_summary": "Summary.",
                "p082_recovery_matrix_readback": readback
            })
            .to_string(),
        )
    }

    #[test]
    fn all_reason_codes_present_and_unique() {
        let seen: std::collections::HashSet<_> = ALL_REASON_CODES.iter().copied().collect();
        assert_eq!(seen.len(), ALL_REASON_CODES.len());
        assert!(ALL_REASON_CODES.len() >= 19);
    }

    #[test]
    fn all_scenario_ids_present_and_unique() {
        let seen: std::collections::HashSet<_> = SCENARIO_IDS.iter().copied().collect();
        assert_eq!((seen.len(), SCENARIO_IDS.len()), (17, 17));
    }

    #[test]
    fn parse_valid_envelope() {
        let env = build_rejected_command_error_envelope(
            REASON_INVALID_STAGE_FOR_RETRY,
            "RetryStage",
            "Stage is not in a retryable status.",
            r02_valid(REASON_INVALID_STAGE_FOR_RETRY),
        );
        assert_eq!(
            parse_command_journal_error_envelope(&env).unwrap()["reason_code"].as_str(),
            Some(REASON_INVALID_STAGE_FOR_RETRY)
        );
    }

    #[test]
    fn build_rejected_command_error_envelope_sanitizes_summary_and_readback_strings() {
        let r = with_field(
            r02_valid(REASON_INVALID_STAGE_FOR_RETRY),
            "recovery_next_action",
            json!(
                "No mutation was performed; api_key: abc access_token xyz sk-test must not leak."
            ),
        );
        let env = build_rejected_command_error_envelope(
            REASON_INVALID_STAGE_FOR_RETRY,
            "RetryStage",
            "Rejected retry with password: hunter2 secret abc123 authorization: Bearer auth123",
            r,
        );
        for leaked in ["sk-test", "abc", "xyz", "hunter2", "abc123", "auth123"] {
            assert!(!env.contains(leaked), "leaked {leaked}: {env}");
        }
        assert_eq!(
            parse_command_journal_error_envelope(&env).unwrap()["p082_recovery_matrix_readback"]
                ["diagnostic_redaction"],
            json!("partial")
        );
    }

    #[test]
    fn parse_legacy_plain_text_error_is_safe() {
        assert!(
            parse_command_journal_error_envelope("stage is not retryable: status=completed")
                .is_none()
        );
    }

    #[test]
    fn parse_malformed_json_envelope_is_safe() {
        assert!(parse_command_journal_error_envelope(
            r#"{"schema_version":"p082_rejected_command_error_v1"}"#
        )
        .is_none());
    }

    #[test]
    fn build_readback_v1_has_all_required_fields() {
        let r = r01_base(Some(SOURCE_KEY_STARTUP_REPAIRS_NOTES), NOW);
        assert_eq!(r["schema_version"], SCHEMA_READBACK_V1);
        assert_eq!(r["scenario_id"], "P082-R01");
        assert_eq!(r["recovery_reason_code"], REASON_STARTUP_REQUEUE_ONCE);
    }

    #[test]
    fn validate_readback_v1_shape_rejects_empty_startup_source_command_journal_id() {
        let s = with_field(startup_summary(), "source_command_journal_id", json!(""));
        assert!(!ok(&set_readback_startup_repair(
            r01_base(Some(SOURCE_KEY_STARTUP_REPAIRS_NOTES), NOW),
            s,
            None
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_omitted_optional_subcontract_fields() {
        for key in [
            "recovery_retry_identifier_guidance",
            "recovery_late_output_settlement",
            "recovery_startup_repair_summary",
            "source_json_key",
        ] {
            let mut r = r02_valid(REASON_INVALID_STAGE_FOR_RETRY);
            r.as_object_mut().unwrap().remove(key);
            assert!(!ok(&r), "omitted {key}");
        }
    }

    #[test]
    fn validate_readback_v1_shape_requires_xcode_r05_message_for_repaired_rows() {
        let s = with_field(startup_summary(), "xcode_required", json!(true));
        let r = rb(
            "P082-R05",
            "repaired",
            "retry",
            REASON_STARTUP_STALLED,
            Some(SOURCE_KEY_WORK_ITEMS_STARTUP_RECOVERY),
        );
        assert!(!ok(&set_readback_startup_repair(r, s, None)));
    }

    #[test]
    fn valid_scenario_statuses_are_correct() {
        for s in [
            "repaired",
            "rejected",
            "held",
            "pending",
            "cancelled",
            "not_applicable",
        ] {
            assert!(VALID_SCENARIO_STATUSES.contains(&s));
        }
        for bad in ["resolved", "active"] {
            assert!(!VALID_SCENARIO_STATUSES.contains(&bad));
        }
    }

    #[test]
    fn valid_recovery_decisions_are_correct() {
        for d in [
            "retry",
            "wait",
            "reconcile_side_effects",
            "operator_approval_required",
            "inspect_duplicate_owner",
            "cancel",
            "no_mutation",
        ] {
            assert!(VALID_RECOVERY_DECISIONS.contains(&d));
        }
        for bad in ["repair_converged", "held", "cancelled"] {
            assert!(!VALID_RECOVERY_DECISIONS.contains(&bad));
        }
    }

    #[test]
    fn valid_projection_integrities_include_tamper_detected() {
        for v in ["tamper_detected", "valid", "stale", "unavailable"] {
            assert!(VALID_PROJECTION_INTEGRITIES.contains(&v));
        }
    }

    #[test]
    fn parse_envelope_with_invalid_nested_status_returns_none() {
        let bad = with_field(r01_base(None, NOW), "scenario_status", json!("resolved"));
        assert!(parse_env(REASON_STARTUP_REQUEUE_ONCE, "StartupRepair", bad).is_none());
    }

    #[test]
    fn set_readback_side_effect_hold_sets_non_null_r07_fields() {
        let base = rb(
            "P082-R07",
            "held",
            "reconcile_side_effects",
            REASON_REQUIRES_EFFECT_RECONCILIATION,
            Some(SOURCE_KEY_COMMAND_JOURNAL_ERROR),
        );
        assert!(
            base["recovery_side_effect_blocking_status"].is_null()
                && base["recovery_operator_message"].is_null()
        );
        let msg = "Retry blocked: unresolved side-effect ledger entries exist.";
        let p = set_readback_side_effect_hold(base, "unresolved_side_effect_entries", msg);
        assert_eq!(
            p["recovery_side_effect_blocking_status"],
            "unresolved_side_effect_entries"
        );
        assert_eq!(p["recovery_operator_message"], msg);
        assert_eq!(
            (
                &p["scenario_id"],
                &p["scenario_status"],
                &p["schema_version"]
            ),
            (
                &json!("P082-R07"),
                &json!("held"),
                &json!(SCHEMA_READBACK_V1)
            )
        );
    }

    #[test]
    fn set_readback_side_effect_hold_passes_through_sentinel() {
        let s = validation_error_sentinel("invalid scenario_status 'bad'".into());
        assert_eq!(set_readback_side_effect_hold(s.clone(), "status", "msg"), s);
    }

    #[test]
    fn parse_envelope_with_non_canonical_scenario_id_returns_none() {
        let mut bad = r02_valid(REASON_RESUME_CLAIM_STATUS);
        for (k, v) in [
            ("scenario_id", json!("P082-legacy-command-error")),
            ("scenario_status", json!("held")),
            ("recovery_decision", json!("wait")),
            ("recovery_projection_integrity", json!("unavailable")),
            ("source_json_key", Value::Null),
        ] {
            bad[k] = v;
        }
        assert!(parse_env(REASON_RESUME_CLAIM_STATUS, "RetryStage", bad).is_none());
    }

    #[test]
    fn parse_envelope_with_empty_next_action_for_non_not_applicable_returns_none() {
        let bad = with_field(
            with_field(
                r02_valid(REASON_INVALID_STAGE_FOR_RETRY),
                "recovery_next_action",
                json!(""),
            ),
            "source_json_key",
            Value::Null,
        );
        assert!(parse_env(REASON_INVALID_STAGE_FOR_RETRY, "RetryStage", bad).is_none());
    }

    #[test]
    fn validate_readback_v1_shape_accepts_valid_row() {
        assert!(ok(&r01_valid()));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_non_canonical_scenario_id() {
        assert!(!ok(&with_field(
            r01_base(None, NOW),
            "scenario_id",
            json!("P082-tampered-id")
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_missing_updated_at() {
        let mut r = r01_base(None, NOW);
        r.as_object_mut().unwrap().remove("updated_at");
        assert!(!ok(&r));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_non_iso_updated_at() {
        assert!(!ok(&set_readback_startup_repair(
            r01_base(Some(SOURCE_KEY_STARTUP_REPAIRS_NOTES), "not-a-timestamp"),
            startup_summary(),
            None
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_missing_required_startup_summary() {
        assert!(!ok(&r01_base(Some(SOURCE_KEY_STARTUP_REPAIRS_NOTES), NOW)));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_missing_required_late_output_settlement() {
        let r = with_field(
            with_field(r17_base(), "scenario_id", json!("P082-R03")),
            "recovery_reason_code",
            json!(REASON_IGNORED_LATE_OUTPUTS),
        );
        assert!(!ok(&r));
    }

    #[test]
    fn validate_readback_v1_shape_accepts_required_late_output_settlement() {
        assert!(ok(&set_readback_late_output_settlement(
            r17_base(),
            late_output(true)
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_cancelled_late_output_terminal_status() {
        let s = with_field(
            late_output(true),
            "source_work_item_terminal_status",
            json!("cancelled"),
        );
        assert!(!ok(&set_readback_late_output_settlement(r17_base(), s)));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_missing_required_identifier_guidance() {
        assert!(!ok(&r08_base()));
    }

    #[test]
    fn validate_readback_v1_shape_accepts_required_identifier_guidance() {
        assert!(ok(&set_readback_identifier_guidance(
            r08_base(),
            guidance()
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_side_effect_status_on_unrelated_scenario() {
        assert!(!ok(&with_field(
            r01_valid(),
            "recovery_side_effect_blocking_status",
            json!("unresolved_side_effect_entries")
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_identifier_guidance_on_unrelated_scenario() {
        assert!(!ok(&with_field(
            r02_valid(REASON_RESUME_CLAIM_STATUS),
            "recovery_retry_identifier_guidance",
            guidance()
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_late_output_settlement_on_unrelated_scenario() {
        assert!(!ok(&with_field(
            r01_valid(),
            "recovery_late_output_settlement",
            late_output(false)
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_startup_summary_on_unrelated_scenario() {
        assert!(!ok(&with_field(
            r02_valid(REASON_RESUME_CLAIM_STATUS),
            "recovery_startup_repair_summary",
            startup_summary()
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_null_json_source_key_for_json_owner() {
        assert!(!ok(&with_field(
            r02_valid(REASON_INVALID_STAGE_FOR_RETRY),
            "source_json_key",
            Value::Null
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_wrong_json_source_key_for_json_owner() {
        assert!(!ok(&set_readback_startup_repair(
            r01_base(Some(SOURCE_KEY_COMMAND_JOURNAL_ERROR), NOW),
            startup_summary(),
            None
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_null_source_json_key_for_pending_approval_row() {
        assert!(!ok(&rb(
            "P082-R09",
            "pending",
            "operator_approval_required",
            REASON_APPROVAL_PENDING_OPERATOR_ACTION_REQUIRED,
            None
        )));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_wrong_json_source_key_for_duplicate_owner_rows() {
        for (id, reason) in [
            ("P082-R04", REASON_DUPLICATE_OWNER_REPAIRED),
            ("P082-R10", REASON_DUPLICATE_MEDIATION_OWNER_REJECTED),
        ] {
            assert!(!ok(&rb(
                id,
                "rejected",
                "inspect_duplicate_owner",
                reason,
                Some(SOURCE_KEY_COMMAND_JOURNAL_ERROR)
            )));
        }
    }

    #[test]
    fn validate_readback_v1_shape_requires_r06_approved_owner_key() {
        let r = with_field(
            rb(
                "P082-R06",
                "held",
                "wait",
                REASON_NEEDS_EFFECT_RECONCILIATION,
                None,
            ),
            "recovery_projection_integrity",
            json!("stale"),
        );
        assert!(!ok(&r));
    }

    #[test]
    fn validate_readback_v1_shape_accepts_null_source_json_key_for_legacy_error_fallback() {
        let r = with_field(
            rb("P082-R02", "held", "wait", REASON_RESUME_CLAIM_STATUS, None),
            "recovery_projection_integrity",
            json!("unavailable"),
        );
        assert!(ok(&r));
    }

    #[test]
    fn validate_readback_v1_shape_rejects_empty_next_action_for_non_not_applicable() {
        assert!(!ok(&with_field(
            r01_base(None, NOW),
            "recovery_next_action",
            json!("")
        )));
    }

    #[test]
    fn parse_envelope_with_invalid_nested_decision_returns_none() {
        let bad = with_field(
            r01_base(None, NOW),
            "recovery_decision",
            json!("repair_converged"),
        );
        assert!(parse_env(REASON_STARTUP_REQUEUE_ONCE, "StartupRepair", bad).is_none());
    }
}
