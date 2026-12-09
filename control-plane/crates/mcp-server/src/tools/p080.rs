/// P080 Continuous Stale Execution Reconciliation — MCP tool handlers.
///
/// Three tools are registered:
///   p080.diagnostics.get.v1      — read-only diagnostics page (Phase 1+)
///   p080.reconcile.request.v1    — diagnose_only or repair_if_safe (Phase 1/2+)
///   p080.clear_permanent_hold.v1 — clear a permanent hold (Phase 5+)
// boundary-no-op: internal P080 simplification preserves MCP schemas, auth scope checks, error codes, and response shapes
use anyhow::Result;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use db::repos::p080::{
    get_rollout_control, get_rollout_enabled, p080_repair_phase_reached,
    redact_mcp_readback_json as redact_readback, sanitize_p080_identifier as sanitize_identifier,
    strip_control_and_truncate, MAX_P080_IDENTIFIER_BYTES as MAX_IDENTIFIER_BYTES,
    READBACK_EGRESS_ALLOWED_KEYS as READBACK_ALLOWED_KEYS,
};
use domain::p080::{
    readback_v1_json, P080CursorInvalidReason, P080ErrorCode, P080ExecutorReregistrationState,
    P080HoldReason, P080ProjectionIntegrity, P080RepairAction, P080RequestedAction,
    P080RolloutDisablement, P080RunningTruth, P080SideEffectStatus, P080StaleClass,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::protocol::McpTool;

const P080_MAX_DEPTH: usize = 32;
const P080_MAX_ARRAY_LEN: usize = 500;
const P080_MAX_STRING_BYTES: usize = 16384;
const MAX_FILTER_STRING_BYTES: usize = 128;
const P080_MCP_CURSOR_SCOPE: &str = "mcp";
const P080_MCP_TOOL_NAME: &str = "p080.diagnostics.get.v1";

// ── Schema builders ──────────────────────────────────────────────────────────

fn closed_obj(required: &[&str], props: Value) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("type".into(), json!("object"));
    if !required.is_empty() {
        map.insert("required".into(), json!(required));
    }
    map.insert("additionalProperties".into(), json!(false));
    map.insert("properties".into(), props);
    Value::Object(map)
}

fn str_enum(values: &[&str]) -> Value {
    json!({ "type": "string", "enum": values })
}

fn nullable_str_enum(values: &[&str]) -> Value {
    let mut all = vec![Value::Null];
    all.extend(values.iter().map(|v| Value::String((*v).to_string())));
    json!({ "type": ["string", "null"], "enum": all })
}

fn p080_readback_schema() -> Value {
    closed_obj(
        &[
            "schema_version",
            "run_id",
            "stage_id",
            "work_item_id",
            "stale_class",
            "running_truth",
            "repair_action",
            "hold_reason",
            "projection_updated_at",
            "projection_integrity",
            "executor_reregistration_state",
            "rollout_disablement",
            "side_effect_status",
            "operator_message",
            "evidence_marker_hash",
            "repair_idempotency_key",
        ],
        json!({
            "schema_version": str_enum(&["p080_readback_v1"]),
            "run_id": { "type": "string" },
            "stage_id": { "type": "string" },
            "work_item_id": { "type": "string" },
            "stale_class": str_enum(P080StaleClass::WIRE),
            "running_truth": str_enum(P080RunningTruth::WIRE),
            "repair_action": str_enum(P080RepairAction::WIRE),
            "hold_reason": str_enum(P080HoldReason::WIRE),
            "hold_age_seconds": { "type": ["integer", "null"], "minimum": 0 },
            "next_retry_or_backoff_time": { "type": ["string", "null"] },
            "projection_updated_at": { "type": "string" },
            "projection_integrity": str_enum(P080ProjectionIntegrity::WIRE),
            "executor_reregistration_state": str_enum(P080ExecutorReregistrationState::WIRE),
            "rollout_disablement": str_enum(P080RolloutDisablement::WIRE),
            "side_effect_status": str_enum(P080SideEffectStatus::WIRE),
            "operator_message": { "type": "string" },
            "evidence_marker_hash": { "type": ["string", "null"], "pattern": "^[0-9a-f]{64}$" },
            "repair_idempotency_key": { "type": ["string", "null"], "pattern": "^p080-rik-[0-9a-f]{24}$" }
        }),
    )
}

fn p080_error_response_schema() -> Value {
    closed_obj(
        &["schema_version", "code", "message", "detail"],
        json!({
            "schema_version": str_enum(&["p080_error_response_v1"]),
            "code": str_enum(P080ErrorCode::WIRE),
            "message": { "type": "string" },
            "detail": closed_obj(&[], json!({
                "accepted_schema_versions": { "type": "array", "items": { "type": "string" } },
                "current_phase": { "type": "string" },
                "cursor_reason": str_enum(P080CursorInvalidReason::WIRE),
                "field_path": { "type": "string" },
                "limit": { "type": "integer" },
                "observed": { "type": ["integer", "null"] },
                "reason": { "type": "string" },
                "requested_action": str_enum(P080RequestedAction::WIRE),
                "requested_schema_version": { "type": ["string", "null"] },
                "required_capability": { "type": "string" },
                "retry_after": { "type": ["integer", "null"] },
                "rollout_disablement": str_enum(&["phase_not_reached", "class_disabled", "live_disabled"])
            }))
        }),
    )
}

fn one_of_error(success_schema: Value) -> Value {
    json!({ "oneOf": [success_schema, p080_error_response_schema()] })
}

fn target_input_schema() -> Value {
    closed_obj(
        &["run_id", "stage_id", "work_item_id", "stale_class"],
        json!({
            "run_id": { "type": "string" },
            "stage_id": { "type": "string" },
            "work_item_id": { "type": "string" },
            "stale_class": str_enum(P080StaleClass::WIRE)
        }),
    )
}

fn decision_output_schema(schema_version: &str, decisions: &[&str]) -> Value {
    one_of_error(closed_obj(
        &["schema_version", "decision", "event_id", "operator_message", "readback"],
        json!({
            "schema_version": str_enum(&[schema_version]),
            "decision": str_enum(decisions),
            "event_id": { "type": ["string", "null"] },
            "operator_message": { "type": "string" },
            "readback": p080_readback_schema()
        }),
    ))
}

pub fn tool_specs() -> Vec<McpTool> {
    let diag_out = one_of_error(closed_obj(
        &["schema_version", "items", "page_info", "projection_integrity"],
        json!({
            "schema_version": str_enum(&["p080_diagnostics_get_response_v1"]),
            "items": {
                "type": "array",
                "items": closed_obj(
                    &["readback", "last_repair_event_id", "last_event_at", "recurrence_epoch"],
                    json!({
                        "readback": p080_readback_schema(),
                        "last_repair_event_id": { "type": ["string", "null"] },
                        "last_event_at": { "type": ["string", "null"] },
                        "recurrence_epoch": { "type": "integer" }
                    }),
                )
            },
            "page_info": closed_obj(
                &["next_cursor", "cursor_version", "cursor_expires_at", "has_next_page", "total_count_exact"],
                json!({
                    "next_cursor": { "type": ["string", "null"] },
                    "cursor_version": { "type": "integer", "enum": [1] },
                    "cursor_expires_at": { "type": ["string", "null"] },
                    "has_next_page": { "type": "boolean" },
                    "total_count_exact": { "type": ["integer", "null"] }
                }),
            ),
            "projection_integrity": str_enum(P080ProjectionIntegrity::WIRE)
        }),
    ));

    vec![
        McpTool {
            name: "p080.diagnostics.get.v1".into(),
            description: "Read-only page of stale execution diagnostics. Returns p080_readback_v1 items \
                 with running-truth classification, hold reasons, and projection integrity. \
                 Requires p080:diagnostics capability.".into(),
            input_schema: closed_obj(&[], json!({
                "schema_version": { "type": "string", "description": "Must be \"p080_diagnostics_get_request_v1\"." },
                "filter": closed_obj(&[], json!({
                    "run_id": { "type": ["string", "null"] },
                    "stage_id": { "type": ["string", "null"] },
                    "work_item_id": { "type": ["string", "null"] },
                    "stale_class": nullable_str_enum(P080StaleClass::WIRE),
                    "hold_reason": nullable_str_enum(P080HoldReason::WIRE),
                    "include_recent_repaired": { "type": "boolean" }
                })),
                "page_size": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Items per page (default 50)." },
                "cursor": { "type": ["string", "null"], "description": "Opaque p080_cursor_v1 base64url continuation cursor." },
                "request_total_count": { "type": "boolean", "description": "When true, attempt exact total_count_exact (may be null if budget exceeded)." }
            })),
            output_schema: Some(diag_out),
        },
        McpTool {
            name: "p080.reconcile.request.v1".into(),
            description: "Request reconciliation for a specific stale execution tuple. \
                 diagnose_only is always available; repair_if_safe requires p080:repair \
                 capability and an active rollout phase. Idempotent via operator_request_dedup_key.".into(),
            input_schema: closed_obj(&["schema_version", "target", "requested_action"], json!({
                "schema_version": { "type": "string", "description": "Must be \"p080_reconcile_request_v1\"." },
                "target": target_input_schema(),
                "requested_action": {
                    "type": "string",
                    "enum": P080RequestedAction::WIRE,
                    "description": "diagnose_only: no writes; repair_if_safe: active repair if rollout allows; hold: reserved."
                },
                "operator_request_dedup_key": { "type": "string", "maxLength": 128, "description": "Required for repair_if_safe and hold. Forbidden for diagnose_only." },
                "operator_message": { "type": "string", "description": "Optional operator note (NFC, ≤240 bytes post-redaction)." },
                "expected_predicate_hash": { "type": ["string", "null"], "description": "Optional sha256 hex of expected predicate snapshot." }
            })),
            output_schema: Some(decision_output_schema(
                "p080_reconcile_response_v1",
                &["diagnosed", "repaired", "race_aborted", "held", "delegated", "cleared"],
            )),
        },
        McpTool {
            name: "p080.clear_permanent_hold.v1".into(),
            description: "Clear a permanent hold on a stale execution after manual operator verification. \
                 Enabled only in Phase 5. Requires p080:clear_permanent_hold capability.".into(),
            input_schema: closed_obj(&["schema_version", "target", "operator_request_dedup_key"], json!({
                "schema_version": { "type": "string", "description": "Must be \"p080_clear_permanent_hold_request_v1\"." },
                "target": target_input_schema(),
                "operator_request_dedup_key": { "type": "string", "maxLength": 128 },
                "operator_message": { "type": "string", "description": "Optional operator note (NFC, ≤240 bytes post-redaction)." }
            })),
            output_schema: Some(decision_output_schema(
                "p080_clear_permanent_hold_response_v1",
                &["cleared", "race_aborted"],
            )),
        },
    ]
}

// ── Dispatch & metrics ───────────────────────────────────────────────────────

pub async fn execute(
    tool_name: &str,
    params: Value,
    pool: &SqlitePool,
    principal: &auth::Principal,
) -> Result<Value> {
    let result = match tool_name {
        "p080.diagnostics.get.v1" => handle_diagnostics_get(params, pool, principal).await,
        "p080.reconcile.request.v1" => handle_reconcile_request(params, pool, principal).await,
        "p080.clear_permanent_hold.v1" => handle_clear_permanent_hold(params, pool, principal).await,
        _ => Err(anyhow::anyhow!("Unknown p080 tool: {tool_name}")),
    };

    if let Ok(ref val) = result {
        if let Some(code) = val.get("code").and_then(Value::as_str) {
            let detail = val.get("detail");
            match code {
                "unauthorized_missing_capability" | "unauthenticated" => {
                    let cap = detail
                        .and_then(|d| d.get("required_capability"))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    db::metrics::increment_counter_with_label(
                        "p080_mcp_unauthorized_missing_capability_total",
                        &format!("tool_name={tool_name},missing_capability={cap}"),
                    );
                }
                "action_disabled_in_phase"
                | "class_disabled"
                | "rollout_disabled"
                | "live_disabled" => {
                    let action = detail
                        .and_then(|d| d.get("requested_action"))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    db::metrics::increment_counter_with_label(
                        "p080_mcp_disabled_action_rejected_total",
                        action,
                    );
                }
                "unsupported_version" | "version_mismatch" => {
                    db::metrics::increment_counter_with_label(
                        "p080_mcp_unsupported_version_total",
                        tool_name,
                    );
                }
                "enumeration_budget_exceeded" => {
                    db::metrics::increment_counter(
                        "p080_diagnostics_enumeration_budget_exceeded_total",
                    );
                }
                _ => {}
            }
        }
    }
    result
}

// ── Shared validation & security-ordered helpers ─────────────────────────────

fn p080_error_detail(code: &str, message: &str, detail: Value, readback: Option<Value>) -> Value {
    json!({
        "schema_version": "p080_error_response_v1",
        "code": code,
        "message": message,
        "retry_after": null,
        "readback": readback,
        "detail": detail
    })
}

fn err_resp(code: &str, message: &str, detail: Value) -> Value {
    p080_error_detail(code, message, detail, None)
}

fn check_p080_resource_limits(value: &Value, depth: usize) -> Option<Value> {
    if depth > P080_MAX_DEPTH {
        return Some(err_resp(
            "json_depth_exceeded",
            &format!("JSON nesting depth exceeds limit of {P080_MAX_DEPTH}"),
            json!({ "limit": P080_MAX_DEPTH, "observed": depth }),
        ));
    }
    match value {
        Value::Object(map) => map
            .values()
            .find_map(|v| check_p080_resource_limits(v, depth + 1)),
        Value::Array(arr) if arr.len() > P080_MAX_ARRAY_LEN => Some(err_resp(
            "array_length_exceeded",
            &format!("array length {} exceeds limit of {P080_MAX_ARRAY_LEN}", arr.len()),
            json!({ "limit": P080_MAX_ARRAY_LEN, "observed": arr.len() }),
        )),
        Value::Array(arr) => arr
            .iter()
            .find_map(|v| check_p080_resource_limits(v, depth + 1)),
        Value::String(s) if s.len() > P080_MAX_STRING_BYTES => Some(err_resp(
            "string_too_large",
            &format!(
                "string value length {} exceeds limit of {P080_MAX_STRING_BYTES} bytes",
                s.len()
            ),
            json!({ "limit": P080_MAX_STRING_BYTES, "observed": s.len() }),
        )),
        _ => None,
    }
}

fn check_schema_version(params: &Value, expected: &str) -> Result<(), Value> {
    match params["schema_version"].as_str() {
        Some(v) if v == expected => Ok(()),
        other => Err(err_resp(
            "unsupported_version",
            if other.is_some() {
                format!("schema_version must be \"{expected}\"")
            } else {
                format!("schema_version is required; must be \"{expected}\"")
            }
            .as_str(),
            json!({
                "requested_schema_version": other,
                "accepted_schema_versions": [expected]
            }),
        )),
    }
}

fn check_unknown_fields(params: &Value, allowed: &[&str]) -> Option<Value> {
    params.as_object()?.keys().find_map(|key| {
        (!allowed.contains(&key.as_str())).then(|| {
            err_resp(
                "unknown_field",
                "request contains an unknown top-level field",
                json!({
                    "field_path": key,
                    "reason": "field is not defined in the p080 closed schema for this tool"
                }),
            )
        })
    })
}

fn check_unknown_nested_fields(
    params: &Value,
    field_name: &str,
    allowed_nested_keys: &[&str],
) -> Option<Value> {
    let nested = &params[field_name];
    if nested.is_null() {
        return None;
    }
    let Some(obj) = nested.as_object() else {
        return Some(err_resp(
            "invalid_field",
            &format!("field '{field_name}' must be an object"),
            json!({ "field_path": field_name, "reason": "expected object" }),
        ));
    };
    obj.keys().find_map(|key| {
        (!allowed_nested_keys.contains(&key.as_str())).then(|| {
            err_resp(
                "unknown_field",
                &format!("'{field_name}' contains an unknown field"),
                json!({
                    "field_path": format!("{field_name}.{key}"),
                    "reason": "field is not defined in the p080 closed schema for this nested object"
                }),
            )
        })
    })
}

async fn check_live_disable(pool: &SqlitePool, _tool_name: &str) -> Result<Option<Value>> {
    match get_rollout_control(pool, "live_disable").await {
        Ok(Some(row)) if row.enabled => Ok(Some(err_resp(
            "live_disabled",
            "P080 reconciliation is globally disabled (live_disable active)",
            json!({ "rollout_disablement": "live_disabled" }),
        ))),
        Ok(Some(_)) => Ok(None),
        Ok(None) => Ok(Some(err_resp(
            "live_disabled",
            "P080 rollout-control row (live_disable) is absent; refusing to dispatch (fail-closed)",
            json!({ "rollout_disablement": "live_disabled" }),
        ))),
        Err(_) => Ok(Some(err_resp(
            "internal_error",
            "failed to read live_disable rollout control; refusing to dispatch",
            json!({ "retry_after": null }),
        ))),
    }
}

async fn require_detection_enabled(
    pool: &SqlitePool,
    tool_label: &str,
    requested_action: Option<&str>,
) -> Result<(), Value> {
    if get_rollout_enabled(pool, "detection_only").await {
        return Ok(());
    }
    let mut detail = json!({ "rollout_disablement": "class_disabled" });
    if let Some(action) = requested_action {
        detail["requested_action"] = json!(action);
    }
    Err(err_resp(
        "rollout_disabled",
        &format!("{tool_label} requires detection_only to be enabled"),
        detail,
    ))
}

fn require_run_scope(
    principal: &auth::Principal,
    run_id: Option<&str>,
    msg: &str,
) -> Result<(), Value> {
    auth::check_p080_run_scope(principal, run_id).map_err(|_| {
        err_resp(
            "unauthorized_missing_capability",
            msg,
            json!({ "required_capability": "p080:diagnostics" }),
        )
    })
}

fn require_validated_field(
    obj: &Value,
    key: &str,
    field_path: &str,
    msg: &str,
    validator: fn(&str) -> Option<String>,
) -> Result<String, Value> {
    obj[key]
        .as_str()
        .and_then(validator)
        .ok_or_else(|| err_resp("invalid_field", msg, json!({ "field_path": field_path })))
}

fn sanitize_uuid_id(s: &str) -> Option<String> {
    uuid::Uuid::parse_str(s).ok().map(|u| u.to_string())
}

fn sanitize_filter_string(s: &str) -> Option<String> {
    let cleaned = strip_control_and_truncate(s, MAX_FILTER_STRING_BYTES);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn fallback_readback(run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str) -> Value {
    let now = chrono::Utc::now().to_rfc3339();
    readback_v1_json(
        &strip_control_and_truncate(run_id, MAX_IDENTIFIER_BYTES),
        &strip_control_and_truncate(stage_id, MAX_IDENTIFIER_BYTES),
        &strip_control_and_truncate(work_item_id, MAX_IDENTIFIER_BYTES),
        &strip_control_and_truncate(stale_class, MAX_FILTER_STRING_BYTES),
        "unknown",
        "diagnose_only",
        "none",
        &now,
        "stale",
        "phase_not_reached",
        "not_applicable",
        "",
        None,
        None,
    )
}

fn redact_reconcile_response_readback(mut response: Value) -> Value {
    if let Some(readback) = response.get_mut("readback") {
        let raw = std::mem::take(readback);
        *readback = redact_readback(raw);
    }
    response
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ── Diagnostics Get Handler ──────────────────────────────────────────────────

async fn handle_diagnostics_get(
    params: Value,
    pool: &SqlitePool,
    principal: &auth::Principal,
) -> Result<Value> {
    if let Some(err) = check_p080_resource_limits(&params, 0) {
        return Ok(err);
    }
    if let Err(err) = check_schema_version(&params, "p080_diagnostics_get_request_v1") {
        return Ok(err);
    }
    if let Some(err) = check_unknown_fields(
        &params,
        &["schema_version", "filter", "page_size", "cursor", "request_total_count"],
    ) {
        return Ok(err);
    }
    if let Some(err) = check_unknown_nested_fields(
        &params,
        "filter",
        &["run_id", "stage_id", "work_item_id", "stale_class", "hold_reason", "include_recent_repaired"],
    ) {
        return Ok(err);
    }

    let filter = match extract_filter(&params) {
        Ok(f) => f,
        Err(err) => return Ok(err),
    };
    if let Err(err) = require_run_scope(
        principal,
        filter.run_id.as_deref(),
        "p080:diagnostics capability required; run_scope must include the requested run_id",
    ) {
        return Ok(err);
    }
    if let Some(err) = check_live_disable(pool, "p080.diagnostics.get.v1").await? {
        return Ok(err);
    }
    if let Err(err) = require_detection_enabled(pool, "p080.diagnostics.get.v1", None).await {
        return Ok(err);
    }

    let include_recent_repaired = filter.include_recent_repaired;
    let filter_hash = compute_p080_filter_hash(
        &filter,
        P080_MCP_CURSOR_SCOPE,
        P080_MCP_TOOL_NAME,
        include_recent_repaired,
    );
    let current_gen = db::repos::p080::get_current_projection_generation(pool, &filter).await;

    let cursor_after = match decode_p080_cursor(params["cursor"].as_str(), &filter_hash, current_gen)
    {
        Ok(after) => after,
        Err(err) => return Ok(err),
    };

    let page_size = params["page_size"].as_u64().unwrap_or(50).clamp(1, 200) as usize;
    let total_count_exact = if params["request_total_count"].as_bool().unwrap_or(false) {
        match db::repos::p080::count_readback_matching_budgeted(pool, &filter).await? {
            Some(count) => json!(count),
            None => {
                return Ok(json!({
                    "schema_version": "p080_error_response_v1",
                    "code": "enumeration_budget_exceeded",
                    "message": "total_count exact count exceeds budget; narrow your filter or omit request_total_count",
                    "retry_after": 30,
                    "readback": null,
                    "detail": { "budget_kind": "total_count" }
                }));
            }
        }
    } else {
        Value::Null
    };

    let mut rows = db::repos::p080::list_readback_page_keyset(
        pool,
        filter,
        page_size + 1,
        cursor_after.as_ref(),
    )
    .await?;
    let has_next_page = rows.len() > page_size;
    if has_next_page {
        rows.truncate(page_size);
    }

    let (next_cursor, cursor_expires_at) = if has_next_page {
        if let Some(r) = rows.last() {
            let lot = json!({
                "projection_updated_at": r.projection_updated_at,
                "run_id": r.run_id,
                "stage_id": r.stage_id,
                "work_item_id": r.work_item_id
            });
            let (token, expires_at) =
                encode_p080_cursor(&filter_hash, current_gen, include_recent_repaired, lot);
            (Value::String(token), Value::String(expires_at))
        } else {
            (Value::Null, Value::Null)
        }
    } else {
        (Value::Null, Value::Null)
    };

    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        let parsed = serde_json::from_str::<Value>(&row.readback_json);
        if let Ok(Value::Object(ref obj)) = parsed {
            let unknown_count = obj
                .keys()
                .filter(|k| !READBACK_ALLOWED_KEYS.contains(&k.as_str()))
                .count();
            if unknown_count > 0 {
                return Ok(err_resp(
                    "unknown_field",
                    "readback_json contains unknown keys; closed-schema contract violated",
                    json!({
                        "field_path": "readback_json.<redacted>",
                        "unknown_key_count": unknown_count
                    }),
                ));
            }
        }
        let readback = parsed.map(redact_readback).unwrap_or_else(|_| {
            redact_readback(readback_v1_json(
                &row.run_id,
                &row.stage_id,
                &row.work_item_id,
                &row.stale_class,
                "useful",
                "diagnose_only",
                "none",
                &row.projection_updated_at,
                "stale",
                "phase_not_reached",
                "not_applicable",
                "[readback parse error — stale rebuild]",
                None,
                None,
            ))
        });
        items.push(json!({
            "readback": readback,
            "last_repair_event_id": row.last_repair_event_id,
            "last_event_at": row.projection_updated_at,
            "recurrence_epoch": row.recurrence_epoch
        }));
    }

    Ok(json!({
        "schema_version": "p080_diagnostics_get_response_v1",
        "items": items,
        "page_info": {
            "next_cursor": next_cursor,
            "cursor_version": 1,
            "cursor_expires_at": cursor_expires_at,
            "has_next_page": has_next_page,
            "total_count_exact": total_count_exact
        },
        "projection_integrity": "valid"
    }))
}

fn extract_filter(params: &Value) -> Result<db::repos::p080::ReadbackFilter, Value> {
    let f = &params["filter"];
    let extract_opt = |field: &str, validator: fn(&str) -> Option<String>, reason: &str, msg_suffix: &str| {
        match f[field].as_str() {
            None => Ok(None),
            Some(s) => validator(s).map(Some).ok_or_else(|| {
                err_resp(
                    "invalid_field",
                    &format!("filter.{field} is {msg_suffix}"),
                    json!({ "field_path": format!("filter.{field}"), "reason": reason }),
                )
            }),
        }
    };
    Ok(db::repos::p080::ReadbackFilter {
        run_id: extract_opt(
            "run_id",
            sanitize_identifier,
            "present but failed identifier validation",
            "present but invalid (empty, oversized, or contains control characters)",
        )?,
        stage_id: extract_opt(
            "stage_id",
            sanitize_identifier,
            "present but failed identifier validation",
            "present but invalid (empty, oversized, or contains control characters)",
        )?,
        work_item_id: extract_opt(
            "work_item_id",
            sanitize_identifier,
            "present but failed identifier validation",
            "present but invalid (empty, oversized, or contains control characters)",
        )?,
        stale_class: extract_opt(
            "stale_class",
            sanitize_filter_string,
            "present but empty after control-character stripping",
            "present but empty after sanitization",
        )?,
        hold_reason: extract_opt(
            "hold_reason",
            sanitize_filter_string,
            "present but empty after control-character stripping",
            "present but empty after sanitization",
        )?,
        include_recent_repaired: f["include_recent_repaired"].as_bool().unwrap_or(false),
    })
}

// ── Cursor codec ─────────────────────────────────────────────────────────────

fn compute_p080_filter_hash(
    filter: &db::repos::p080::ReadbackFilter,
    cursor_scope: &str,
    tool_name: &str,
    include_recent_repaired: bool,
) -> String {
    let mut h = Sha256::new();
    for part in [
        cursor_scope,
        tool_name,
        filter.run_id.as_deref().unwrap_or(""),
        filter.stage_id.as_deref().unwrap_or(""),
        filter.work_item_id.as_deref().unwrap_or(""),
        filter.stale_class.as_deref().unwrap_or(""),
        filter.hold_reason.as_deref().unwrap_or(""),
        if include_recent_repaired { "1" } else { "0" },
    ] {
        h.update(part.as_bytes());
        h.update(b"\x00");
    }
    let bytes: [u8; 32] = h.finalize().into();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn encode_p080_cursor(
    filter_hash: &str,
    projection_generation: i64,
    include_recent_repaired: bool,
    last_ordering_tuple: Value,
) -> (String, String) {
    let expires_at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let payload = json!({
        "cursor_version": 1,
        "cursor_scope": P080_MCP_CURSOR_SCOPE,
        "tool_name": P080_MCP_TOOL_NAME,
        "filter_hash": filter_hash,
        "projection_generation": projection_generation,
        "include_recent_repaired": include_recent_repaired,
        "last_ordering_tuple": last_ordering_tuple,
        "expires_at": expires_at
    });
    (URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes()), expires_at)
}

fn cursor_err(reason: &str, msg: &str) -> Value {
    err_resp("invalid_cursor", msg, json!({ "cursor_reason": reason }))
}

fn decode_p080_cursor(
    cursor: Option<&str>,
    filter_hash: &str,
    current_projection_generation: i64,
) -> Result<Option<db::repos::p080::KeysetAfter>, Value> {
    let Some(cursor) = cursor.filter(|c| !c.is_empty()) else {
        return Ok(None);
    };
    if cursor.len() > 2048 {
        return Err(cursor_err("malformed", "cursor exceeds maximum allowed length"));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| cursor_err("malformed", "cursor is malformed"))?;
    let json_str =
        std::str::from_utf8(&bytes).map_err(|_| cursor_err("malformed", "cursor is malformed"))?;
    let data: Value =
        serde_json::from_str(json_str).map_err(|_| cursor_err("malformed", "cursor is malformed"))?;

    match data["cursor_version"].as_i64() {
        Some(1) => {}
        Some(_) => return Err(cursor_err("version_mismatch", "cursor has an unrecognised cursor_version")),
        None => return Err(cursor_err("malformed", "cursor is missing cursor_version")),
    }
    if data["cursor_scope"].as_str() != Some(P080_MCP_CURSOR_SCOPE) {
        return Err(cursor_err("filter_changed", "cursor was not issued for this surface"));
    }
    if data["tool_name"].as_str() != Some(P080_MCP_TOOL_NAME) {
        return Err(cursor_err("filter_changed", "cursor was not issued for this tool"));
    }
    if data["projection_generation"]
        .as_i64()
        .is_some_and(|g| g != current_projection_generation)
    {
        return Err(cursor_err(
            "projection_generation_mismatch",
            "cursor was issued at a different projection_generation; re-issue the query",
        ));
    }
    let expires_at_str = data["expires_at"]
        .as_str()
        .ok_or_else(|| cursor_err("malformed", "cursor is missing expires_at"))?;
    let expires_at = chrono::DateTime::parse_from_rfc3339(expires_at_str)
        .map_err(|_| cursor_err("malformed", "cursor has unparseable expires_at"))?;
    if chrono::Utc::now() > expires_at.with_timezone(&chrono::Utc) {
        return Err(cursor_err(
            "expired",
            "cursor has expired; re-issue the query from the beginning",
        ));
    }
    let fh = data["filter_hash"]
        .as_str()
        .ok_or_else(|| cursor_err("malformed", "cursor is missing filter_hash"))?;
    if fh != filter_hash {
        return Err(cursor_err(
            "filter_changed",
            "cursor was issued for different filter parameters",
        ));
    }

    let lot = &data["last_ordering_tuple"];
    let req_lot = |field: &str| {
        lot[field].as_str().map(str::to_string).ok_or_else(|| {
            cursor_err(
                "malformed",
                &format!("cursor last_ordering_tuple is missing {field}"),
            )
        })
    };
    Ok(Some(db::repos::p080::KeysetAfter {
        projection_updated_at: req_lot("projection_updated_at")?,
        run_id: req_lot("run_id")?,
        stage_id: req_lot("stage_id")?,
        work_item_id: req_lot("work_item_id")?,
    }))
}

// ── Reconcile Request Handler ────────────────────────────────────────────────

async fn handle_reconcile_request(
    params: Value,
    pool: &SqlitePool,
    principal: &auth::Principal,
) -> Result<Value> {
    if let Some(err) = check_p080_resource_limits(&params, 0) {
        return Ok(err);
    }
    if let Err(err) = check_schema_version(&params, "p080_reconcile_request_v1") {
        return Ok(err);
    }

    let requested_action = match params["requested_action"]
        .as_str()
        .map(str::parse::<P080RequestedAction>)
    {
        Some(Ok(action)) => action,
        Some(Err(_)) => {
            return Ok(err_resp(
                "invalid_field",
                "requested_action must be one of: diagnose_only, repair_if_safe, hold",
                json!({
                    "field_path": "requested_action",
                    "reason": "value not in closed vocabulary: diagnose_only | repair_if_safe | hold"
                }),
            ));
        }
        None => {
            return Ok(err_resp(
                "invalid_field",
                "requested_action is required",
                json!({
                    "field_path": "requested_action",
                    "reason": "field is required but absent or null"
                }),
            ));
        }
    };
    let action_str = requested_action.as_str();

    if requested_action != P080RequestedAction::DiagnoseOnly
        && matches!(principal.class, auth::PrincipalClass::ReadOnlyOperator)
    {
        return Ok(err_resp(
            "unauthorized_missing_capability",
            "read_only_operator may only request diagnose_only; repair_if_safe and hold require Operator",
            json!({ "required_capability": "p080:repair", "requested_action": action_str }),
        ));
    }

    if let Some(err) = check_unknown_fields(
        &params,
        &[
            "schema_version",
            "target",
            "requested_action",
            "operator_request_dedup_key",
            "operator_message",
            "expected_predicate_hash",
        ],
    ) {
        return Ok(err);
    }
    if let Some(err) = check_unknown_nested_fields(
        &params,
        "target",
        &["run_id", "stage_id", "work_item_id", "stale_class"],
    ) {
        return Ok(err);
    }

    let early_run_id = params["target"]["run_id"]
        .as_str()
        .and_then(sanitize_identifier);
    if let Err(err) = require_run_scope(
        principal,
        early_run_id.as_deref(),
        "p080:diagnostics capability required; run_scope must include target.run_id",
    ) {
        return Ok(err);
    }

    if let Some(err) = check_live_disable(pool, "p080.reconcile.request.v1").await? {
        return Ok(err);
    }

    if let Some(key) = params["operator_request_dedup_key"].as_str() {
        if key.len() > 128 {
            return Ok(err_resp(
                "invalid_dedup_key",
                "operator_request_dedup_key exceeds maximum length of 128 bytes",
                json!({ "field_path": "operator_request_dedup_key", "limit": 128, "observed": key.len() }),
            ));
        }
    }
    if let Some(msg) = params["operator_message"].as_str() {
        if msg.len() > 240 {
            return Ok(err_resp(
                "operator_message_too_large",
                "operator_message exceeds maximum length of 240 bytes",
                json!({ "field_path": "operator_message", "limit": 240, "observed": msg.len() }),
            ));
        }
    }
    if requested_action == P080RequestedAction::DiagnoseOnly
        && params["operator_request_dedup_key"].as_str().is_some()
    {
        return Ok(err_resp(
            "invalid_field",
            "operator_request_dedup_key is forbidden for diagnose_only",
            json!({
                "field_path": "operator_request_dedup_key",
                "reason": "field is not permitted when requested_action=diagnose_only"
            }),
        ));
    }

    match requested_action {
        P080RequestedAction::DiagnoseOnly => handle_diagnose_only(&params, pool, principal).await,
        P080RequestedAction::Hold => Ok(err_resp(
            "action_disabled_in_phase",
            "hold is disabled in all P080 phases pending a later proposal",
            json!({ "requested_action": "hold", "current_phase": "phase_1" }),
        )),
        P080RequestedAction::RepairIfSafe => handle_repair_if_safe(&params, pool, principal).await,
    }
}

async fn handle_diagnose_only(
    params: &Value,
    pool: &SqlitePool,
    principal: &auth::Principal,
) -> Result<Value> {
    if let Err(err) =
        require_detection_enabled(pool, "p080.reconcile.request.v1 diagnose_only", Some("diagnose_only")).await
    {
        return Ok(err);
    }

    let target = &params["target"];
    let run_id = match require_validated_field(
        target,
        "run_id",
        "target.run_id",
        "target.run_id is required and must be a valid UUID",
        sanitize_uuid_id,
    ) {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    if let Err(err) = require_run_scope(
        principal,
        Some(run_id.as_str()),
        "p080:diagnostics capability required; run_scope must include target.run_id",
    ) {
        return Ok(err);
    }
    let stage_id = match require_validated_field(
        target,
        "stage_id",
        "target.stage_id",
        "target.stage_id is required, must be non-empty, <= 256 bytes, and contain no control characters",
        sanitize_identifier,
    ) {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let work_item_id = match require_validated_field(
        target,
        "work_item_id",
        "target.work_item_id",
        "target.work_item_id is required and must be a valid UUID",
        sanitize_uuid_id,
    ) {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let stale_class = match target["stale_class"].as_str().filter(|s| !s.is_empty()) {
        Some(s) if s.parse::<P080StaleClass>().is_ok() => s.to_string(),
        Some(_) => {
            return Ok(err_resp(
                "invalid_field",
                "target.stale_class is not a recognised P080 class",
                json!({ "field_path": "target.stale_class" }),
            ))
        }
        None => {
            return Ok(err_resp(
                "invalid_field",
                "target.stale_class is required",
                json!({ "field_path": "target.stale_class" }),
            ))
        }
    };

    let readback = match db::repos::p080::get_readback(
        pool,
        &run_id,
        &stage_id,
        &work_item_id,
        &stale_class,
    )
    .await
    {
        Ok(Some(row)) => {
            let mut rb = serde_json::from_str(&row.readback_json)
                .unwrap_or_else(|_| fallback_readback(&run_id, &stage_id, &work_item_id, &stale_class));
            if rb.get("running_truth").and_then(Value::as_str) == Some("stale_suspected")
                && rb.get("evidence_marker_hash").map_or(true, Value::is_null)
            {
                if let Ok(hash) = db::repos::p080::compute_repair_predicate_hash(
                    pool,
                    &run_id,
                    &stage_id,
                    &work_item_id,
                    &stale_class,
                )
                .await
                {
                    rb["evidence_marker_hash"] = Value::String(hash);
                }
            }
            redact_readback(rb)
        }
        _ => fallback_readback(&run_id, &stage_id, &work_item_id, &stale_class),
    };

    Ok(json!({
        "schema_version": "p080_reconcile_response_v1",
        "decision": "diagnosed",
        "event_id": null,
        "operator_message": "",
        "readback": readback
    }))
}

async fn handle_repair_if_safe(
    params: &Value,
    pool: &SqlitePool,
    principal: &auth::Principal,
) -> Result<Value> {
    if !matches!(principal.class, auth::PrincipalClass::Operator) {
        return Ok(err_resp(
            "unauthorized_missing_capability",
            "repair_if_safe requires p080:repair capability; Operator class required",
            json!({ "required_capability": "p080:repair", "requested_action": "repair_if_safe" }),
        ));
    }

    let target = &params["target"];
    let id_msg = |f: &str| {
        format!("target.{f} is required, must be non-empty, <= 256 bytes, and contain no control characters")
    };
    let run_id = match require_validated_field(target, "run_id", "target.run_id", &id_msg("run_id"), sanitize_identifier) {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let stage_id = match require_validated_field(target, "stage_id", "target.stage_id", &id_msg("stage_id"), sanitize_identifier) {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let work_item_id = match require_validated_field(target, "work_item_id", "target.work_item_id", &id_msg("work_item_id"), sanitize_identifier) {
        Ok(v) => v,
        Err(err) => return Ok(err),
    };
    let stale_class = match target["stale_class"].as_str() {
        Some(sc @ ("acp_startup_stale" | "scheduler_ownership_drift")) => sc,
        Some(_) => {
            return Ok(err_resp(
                "rollout_disabled",
                "repair_if_safe supports acp_startup_stale and scheduler_ownership_drift; other classes remain fail-closed",
                json!({ "rollout_disablement": "class_disabled", "requested_action": "repair_if_safe" }),
            ))
        }
        None => {
            return Ok(err_resp(
                "invalid_field",
                "target.stale_class is required",
                json!({ "field_path": "target.stale_class" }),
            ))
        }
    };
    let Some(dedup_key) = params["operator_request_dedup_key"]
        .as_str()
        .and_then(sanitize_identifier)
    else {
        return Ok(err_resp(
            "invalid_dedup_key",
            "operator_request_dedup_key is required for repair_if_safe",
            json!({ "field_path": "operator_request_dedup_key", "requested_action": "repair_if_safe" }),
        ));
    };

    let rollout = match get_rollout_control(pool, stale_class).await {
        Ok(Some(row)) => row,
        _ => {
            return Ok(err_resp(
                "rollout_disabled",
                "repair_if_safe rollout row is missing or unreadable",
                json!({ "rollout_disablement": "phase_not_reached", "requested_action": "repair_if_safe" }),
            ))
        }
    };
    if !rollout.enabled {
        return Ok(err_resp(
            "class_disabled",
            &format!("repair_if_safe is disabled for {stale_class}"),
            json!({ "rollout_disablement": "class_disabled", "requested_action": "repair_if_safe" }),
        ));
    }
    if !p080_repair_phase_reached(stale_class, &rollout.phase) {
        return Ok(err_resp(
            "rollout_disabled",
            "repair_if_safe is not yet enabled (rollout phase not reached for this class)",
            json!({ "rollout_disablement": "phase_not_reached", "requested_action": "repair_if_safe" }),
        ));
    }

    let now = chrono::Utc::now();
    let now_str = now.to_rfc3339();
    let expires_at = (now + chrono::Duration::hours(24)).to_rfc3339();
    let Ok(Some(live_disable_row)) = get_rollout_control(pool, "live_disable").await else {
        return Ok(err_resp(
            "live_disabled",
            "P080 rollout-control row (live_disable) is absent; refusing to dispatch (fail-closed)",
            json!({ "rollout_disablement": "live_disabled" }),
        ));
    };
    let live_disable_generation = live_disable_row.generation;
    let principal_class = principal.class.to_string();
    let request_fingerprint = compute_p080_operator_request_fingerprint(
        &run_id,
        &stage_id,
        &work_item_id,
        stale_class,
        "repair_if_safe",
        params["operator_message"].as_str(),
        params["expected_predicate_hash"].as_str(),
    );
    let repair_class_enabled_hash = sha256_hex(
        format!(
            "class:{}\0enabled:{}\0phase:{}\0generation:{}",
            rollout.class, rollout.enabled, rollout.phase, rollout.generation
        )
        .as_bytes(),
    );
    const P080_AUTH_POLICY_GENERATION: i64 = 1;
    const P080_SECRET_GENERATION_ID: &str = "principal-table-v1";

    if let Some(entry) = db::repos::p080::get_dedup_entry(
        pool,
        &principal.id,
        "p080.reconcile.request.v1",
        &dedup_key,
        &now_str,
    )
    .await?
    {
        let same_fence = entry.request_fingerprint == request_fingerprint
            && entry.requested_action == "repair_if_safe"
            && entry.principal_class == principal_class
            && entry.auth_policy_generation == P080_AUTH_POLICY_GENERATION
            && entry.secret_generation_id == P080_SECRET_GENERATION_ID
            && entry.rollout_phase == rollout.phase
            && entry.repair_class_enabled_hash == repair_class_enabled_hash
            && entry.live_disable_generation == live_disable_generation;
        if same_fence {
            let response: Value = serde_json::from_str(&entry.response_json)
                .map_err(|err| anyhow::anyhow!("p080 dedup response_json invalid: {err}"))?;
            return Ok(redact_reconcile_response_readback(response));
        }
        return Ok(err_resp(
            "idempotency_conflict",
            "operator_request_dedup_key was already used for a different P080 repair request or rollout/auth fence",
            json!({
                "field_path": "operator_request_dedup_key",
                "requested_action": "repair_if_safe",
                "reason": "dedup replay fence mismatch"
            }),
        ));
    }

    let dedup_commit = db::repos::p080::P080OperatorDedupCommit {
        principal_id: principal.id.clone(),
        principal_class,
        tool_name: "p080.reconcile.request.v1".into(),
        dedup_key: dedup_key.clone(),
        requested_action: "repair_if_safe".into(),
        rollout_phase: rollout.phase,
        auth_policy_generation: P080_AUTH_POLICY_GENERATION,
        secret_generation_id: P080_SECRET_GENERATION_ID.into(),
        repair_class_enabled_hash,
        live_disable_generation,
        request_fingerprint,
        now_str: now_str.clone(),
        expires_at,
    };

    let expected_pred = params["expected_predicate_hash"].as_str();
    let repair_result = db::repos::p080::repair_stale_class_requeue_invoke_agent_checked(
        pool,
        &run_id,
        &stage_id,
        &work_item_id,
        stale_class,
        &principal.id,
        expected_pred,
        Some(&dedup_commit),
    )
    .await?;

    match repair_result {
        db::repos::p080::P080RepairRequeueResult::Repaired(outcome) => Ok(json!({
            "schema_version": "p080_reconcile_response_v1",
            "decision": "repaired",
            "event_id": outcome.event_id,
            "operator_message": format!("repair_if_safe accepted for {stale_class}; request fingerprint was consumed"),
            "readback": redact_readback(outcome.readback)
        })),
        db::repos::p080::P080RepairRequeueResult::RaceAborted => Ok(json!({
            "schema_version": "p080_reconcile_response_v1",
            "decision": "race_aborted",
            "event_id": null,
            "operator_message": "repair_if_safe found no stale running InvokeAgent to requeue",
            "readback": fallback_readback(&run_id, &stage_id, &work_item_id, stale_class)
        })),
        db::repos::p080::P080RepairRequeueResult::PredicateRevalidationFailed { expected, actual } => {
            Ok(err_resp(
                "predicate_revalidation_failed",
                "expected_predicate_hash no longer matches the current P080 stale predicate",
                json!({
                    "requested_action": "repair_if_safe",
                    "field_path": "expected_predicate_hash",
                    "expected_predicate_hash": expected,
                    "actual_predicate_hash": actual
                }),
            ))
        }
        db::repos::p080::P080RepairRequeueResult::DedupAlreadyReserved => {
            if let Some(entry) = db::repos::p080::get_dedup_entry(
                pool,
                &principal.id,
                "p080.reconcile.request.v1",
                &dedup_key,
                &now_str,
            )
            .await?
            {
                let response: Value = serde_json::from_str(&entry.response_json).map_err(|err| {
                    anyhow::anyhow!("p080 concurrent dedup response_json invalid: {err}")
                })?;
                return Ok(redact_reconcile_response_readback(response));
            }
            Ok(err_resp(
                "idempotency_conflict",
                "operator_request_dedup_key was reserved by another P080 repair request",
                json!({
                    "field_path": "operator_request_dedup_key",
                    "requested_action": "repair_if_safe",
                    "reason": "dedup reservation conflict"
                }),
            ))
        }
    }
}

fn compute_p080_operator_request_fingerprint(
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
    requested_action: &str,
    operator_message: Option<&str>,
    expected_predicate_hash: Option<&str>,
) -> String {
    let canonical = [
        ("schema_version", "p080_reconcile_request_v1"),
        ("run_id", run_id),
        ("stage_id", stage_id),
        ("work_item_id", work_item_id),
        ("stale_class", stale_class),
        ("requested_action", requested_action),
        ("operator_message", operator_message.unwrap_or("")),
        ("expected_predicate_hash", expected_predicate_hash.unwrap_or("")),
    ]
    .into_iter()
    .map(|(k, v)| format!("{}:{k}:{}:{v}", k.len(), v.len()))
    .collect::<Vec<_>>()
    .join("\0");
    sha256_hex(canonical.as_bytes())
}

// ── Clear Permanent Hold Handler ─────────────────────────────────────────────

async fn handle_clear_permanent_hold(
    params: Value,
    pool: &SqlitePool,
    principal: &auth::Principal,
) -> Result<Value> {
    if let Some(err) = check_p080_resource_limits(&params, 0) {
        return Ok(err);
    }
    if let Err(err) = check_schema_version(&params, "p080_clear_permanent_hold_request_v1") {
        return Ok(err);
    }
    if let Some(err) = check_unknown_fields(
        &params,
        &["schema_version", "target", "operator_request_dedup_key", "operator_message"],
    ) {
        return Ok(err);
    }
    if !matches!(principal.class, auth::PrincipalClass::Operator) {
        return Ok(err_resp(
            "unauthorized_missing_capability",
            "clear_permanent_hold requires p080:clear_permanent_hold capability; Operator class required",
            json!({
                "required_capability": "p080:clear_permanent_hold",
                "requested_action": "clear_permanent_hold"
            }),
        ));
    }
    if let Some(err) = check_live_disable(pool, "p080.clear_permanent_hold.v1").await? {
        return Ok(err);
    }
    Ok(err_resp(
        "action_disabled_in_phase",
        "p080.clear_permanent_hold.v1 is not yet enabled (requires Phase 5)",
        json!({ "requested_action": "clear_permanent_hold", "current_phase": "phase_1" }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn seeded_pool() -> sqlx::SqlitePool {
        let pool = db::pool::create_pool("sqlite::memory:").await.expect("in-memory pool");
        db::repos::p080::seed_rollout_control_if_absent(&pool).await.unwrap();
        pool
    }

    struct RolloutClient<'a> {
        pool: &'a sqlx::SqlitePool,
        principal: auth::Principal,
    }

    impl<'a> RolloutClient<'a> {
        fn new(pool: &'a sqlx::SqlitePool, principal: auth::Principal) -> Self {
            Self { pool, principal }
        }
        fn operator(pool: &'a sqlx::SqlitePool) -> Self {
            Self::new(pool, auth::Principal::new("test-operator", auth::PrincipalClass::Operator))
        }
        fn read_only(pool: &'a sqlx::SqlitePool, id: &str, scope: Option<Vec<&str>>) -> Self {
            let mut p = auth::Principal::new(id, auth::PrincipalClass::ReadOnlyOperator);
            p.run_scope = scope.map(|v| v.into_iter().map(str::to_string).collect());
            Self::new(pool, p)
        }
        async fn call(&self, tool: &str, params: Value) -> Value {
            execute(tool, params, self.pool, &self.principal).await.unwrap()
        }
        async fn diagnostics(&self, params: Value) -> Value {
            self.call("p080.diagnostics.get.v1", params).await
        }
        async fn reconcile(&self, params: Value) -> Value {
            self.call("p080.reconcile.request.v1", params).await
        }
        async fn clear_hold(&self, params: Value) -> Value {
            self.call("p080.clear_permanent_hold.v1", params).await
        }
    }

    fn target(run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str) -> Value {
        json!({ "run_id": run_id, "stage_id": stage_id, "work_item_id": work_item_id, "stale_class": stale_class })
    }

    fn acp_startup_target(run_id: &str, stage_id: &str, work_item_id: &str) -> Value {
        target(run_id, stage_id, work_item_id, "acp_startup_stale")
    }

    fn p080_test_predicate_hash(run_id: &str, stage_id: &str, work_item_id: &str) -> String {
        sha256_hex(format!("{run_id}:{stage_id}:{work_item_id}:acp_startup_stale").as_bytes())
    }

    fn assert_err(val: &Value, expected_code: &str) {
        assert_eq!(val["schema_version"], "p080_error_response_v1");
        assert_eq!(val["code"], expected_code);
    }

    async fn enable_rollout_class(pool: &sqlx::SqlitePool, class: &str) {
        enable_rollout_class_with_phase(pool, class, "phase_2", 1).await;
    }

    async fn enable_rollout_class_with_phase(pool: &sqlx::SqlitePool, class: &str, phase: &str, generation: i64) {
        sqlite_fixture::execute!(
            pool,
            "INSERT OR REPLACE INTO p080_rollout_control_v1
             (class, enabled, phase, generation, updated_at, updated_by_principal_id, reason)
             VALUES (?1, 1, ?2, ?3, '2026-01-01T00:00:00Z', 'system', 'operator_change')",
            class, phase, generation,
        );
    }

    async fn enable_detection_only(pool: &sqlx::SqlitePool) {
        enable_rollout_class_with_phase(pool, "detection_only", "phase_1", 1).await;
    }

    async fn insert_readback_row(pool: &sqlx::SqlitePool, run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str, rb: Value) {
        let now = chrono::Utc::now().to_rfc3339();
        sqlite_fixture::execute!(
            pool,
            "INSERT INTO p080_readback_heartbeats_v1
             (run_id, stage_id, work_item_id, stale_class, projection_generation,
              projection_updated_at, projection_integrity, readback_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, 'valid', ?6, ?5)",
            run_id, stage_id, work_item_id, stale_class, &now, rb.to_string(),
        );
    }

    async fn insert_stale_readback(pool: &sqlx::SqlitePool, run_id: &str, stage_id: &str, work_item_id: &str) {
        insert_stale_readback_for_class(pool, run_id, stage_id, work_item_id, "acp_startup_stale").await;
    }

    async fn insert_stale_readback_for_class(pool: &sqlx::SqlitePool, run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        let rb = readback_v1_json(
            run_id, stage_id, work_item_id, stale_class,
            "stale_suspected", "diagnose_only", "rollout_disabled",
            &now, "valid", "phase_not_reached", "not_applicable", "", None, None,
        );
        insert_readback_row(pool, run_id, stage_id, work_item_id, stale_class, rb).await;
    }

    async fn insert_running_invoke_agent_for_repair(pool: &sqlx::SqlitePool, run_id: &str, stage_id: &str, work_item_id: &str) {
        insert_running_invoke_agent_for_repair_class(pool, run_id, stage_id, work_item_id, "acp_startup_stale").await;
    }

    async fn insert_running_invoke_agent_for_repair_class(
        pool: &sqlx::SqlitePool,
        run_id: &str,
        stage_id: &str,
        work_item_id: &str,
        stale_class: &str,
    ) {
        let now = chrono::Utc::now().to_rfc3339();
        let idea_id = format!("idea-{work_item_id}");
        let se_id = format!("stage-exec-{work_item_id}");
        let ae_id = format!("agent-exec-{work_item_id}");
        sqlite_fixture::execute!(pool, "INSERT INTO ideas (id, title, body, status, created_at) VALUES (?1, 'P080 repair', 'body', 'draft', ?2)", &idea_id, &now);
        sqlite_fixture::execute!(pool, "INSERT INTO runs (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at) VALUES (?1, ?2, 'running', 'wf', 'Workflow', '/tmp/ws', '/tmp/artifacts', ?3)", run_id, &idea_id, &now);
        sqlite_fixture::execute!(pool, "INSERT INTO stage_executions (id, run_id, stage_id, label, status, started_at) VALUES (?1, ?2, ?3, 'Stage', 'running', ?4)", &se_id, run_id, stage_id, &now);
        sqlite_fixture::execute!(pool, "INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, model, status, started_at) VALUES (?1, ?2, 'agent', 'codex', 'model', 'running', ?3)", &ae_id, &se_id, &now);
        sqlite_fixture::execute!(
            pool,
            "INSERT INTO work_items (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, started_at) VALUES (?1, 'invoke_agent', ?2, 'running', ?3, ?4, ?5, ?5, ?5)",
            work_item_id,
            json!({ "stage_execution_id": se_id, "p058_claimed": { "agent_execution_id": ae_id } }).to_string(),
            run_id, stage_id, &now,
        );
        insert_stale_readback_for_class(pool, run_id, stage_id, work_item_id, stale_class).await;
    }

    #[tokio::test]
    async fn p080_missing_live_disable_row_returns_live_disabled() {
        let pool = db::pool::create_pool("sqlite::memory:").await.expect("in-memory pool");
        let client = RolloutClient::operator(&pool);

        let diag = client.diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1"})).await;
        assert_err(&diag, "live_disabled");
        assert_eq!(diag["detail"]["rollout_disablement"], "live_disabled");

        let recon = client.reconcile(json!({
            "schema_version": "p080_reconcile_request_v1",
            "target": acp_startup_target("r", "s", "w"),
            "requested_action": "diagnose_only"
        })).await;
        assert_err(&recon, "live_disabled");
        assert_eq!(recon["detail"]["rollout_disablement"], "live_disabled");

        let cph_no_schema = client.clear_hold(json!({})).await;
        assert_err(&cph_no_schema, "unsupported_version");

        let cph = client.clear_hold(json!({"schema_version": "p080_clear_permanent_hold_request_v1"})).await;
        assert_err(&cph, "live_disabled");
        assert_eq!(cph["detail"]["rollout_disablement"], "live_disabled");
    }

    #[tokio::test]
    async fn p080_deleted_live_disable_row_fails_closed() {
        let pool = seeded_pool().await;
        sqlx::query("DELETE FROM p080_rollout_control_v1 WHERE class = 'live_disable'").execute(&pool).await.unwrap();
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1"}))
            .await;
        assert_eq!(result["code"], "live_disabled");
        assert_eq!(result["detail"]["rollout_disablement"], "live_disabled");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_returns_rollout_disabled_in_phase_0() {
        let pool = seeded_pool().await;
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1"}))
            .await;
        assert_err(&result, "rollout_disabled");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_returns_empty_page_when_detection_only_enabled() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1"}))
            .await;
        assert_eq!(result["schema_version"], "p080_diagnostics_get_response_v1");
        assert_eq!(result["items"].as_array().unwrap().len(), 0);
        assert_eq!(result["projection_integrity"], "valid");
        assert!(result["page_info"]["total_count_exact"].is_null());
    }

    #[tokio::test]
    async fn p080_diagnostics_get_total_count_honors_request_flag() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let client = RolloutClient::operator(&pool);

        let r1 = client.diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1"})).await;
        assert!(r1["page_info"]["total_count_exact"].is_null());
        let r2 = client.diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1", "request_total_count": false})).await;
        assert!(r2["page_info"]["total_count_exact"].is_null());
        let r3 = client.diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1", "request_total_count": true})).await;
        assert_eq!(r3["page_info"]["total_count_exact"], 0);
    }

    #[tokio::test]
    async fn p080_diagnostics_get_is_read_only() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        insert_stale_readback(&pool, "r", "s", "w").await;

        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1"}))
            .await;
        assert_eq!(result["schema_version"], "p080_diagnostics_get_response_v1");
        let gen: i64 = sqlite_fixture::scalar!(&pool, "SELECT projection_generation FROM p080_readback_heartbeats_v1 WHERE run_id='r'");
        assert_eq!(gen, 1, "diagnostics.get must not modify the readback table");
    }

    #[tokio::test]
    async fn p080_schema_version_required_returns_error() {
        let pool = seeded_pool().await;
        let client = RolloutClient::operator(&pool);
        assert_err(&client.diagnostics(json!({})).await, "unsupported_version");
        assert_err(
            &client.reconcile(json!({ "target": acp_startup_target("r", "s", "w"), "requested_action": "diagnose_only" })).await,
            "unsupported_version",
        );
    }

    #[tokio::test]
    async fn p080_reconcile_diagnose_only_returns_diagnosed() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("00000000-0000-0000-0000-000000000001", "stage-001", "00000000-0000-0000-0000-000000000002"),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["schema_version"], "p080_reconcile_response_v1");
        assert_eq!(result["decision"], "diagnosed");
    }

    #[tokio::test]
    async fn p080_reconcile_diagnose_only_gated_by_detection_only() {
        let pool = seeded_pool().await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("00000000-0000-0000-0000-000000000001", "stage-001", "00000000-0000-0000-0000-000000000002"),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_err(&result, "rollout_disabled");
        assert_eq!(result["detail"]["rollout_disablement"], "class_disabled");
    }

    #[tokio::test]
    async fn p080_reconcile_repair_if_safe_returns_rollout_disabled() {
        let pool = seeded_pool().await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-001", "stage-001", "wi-001"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-key-001"
            }))
            .await;
        assert_err(&result, "class_disabled");
        assert_eq!(result["detail"]["rollout_disablement"], "class_disabled");
    }

    #[tokio::test]
    async fn p080_diagnose_only_rejects_dedup_key() {
        let pool = seeded_pool().await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-001", "stage-001", "wi-001"),
                "requested_action": "diagnose_only",
                "operator_request_dedup_key": "should-be-rejected"
            }))
            .await;
        assert_err(&result, "invalid_field");
    }

    #[tokio::test]
    async fn p080_clear_permanent_hold_returns_action_disabled() {
        let pool = seeded_pool().await;
        let result = RolloutClient::operator(&pool)
            .clear_hold(json!({
                "schema_version": "p080_clear_permanent_hold_request_v1",
                "target": acp_startup_target("run-001", "stage-001", "wi-001"),
                "operator_request_dedup_key": "dedup-key-001"
            }))
            .await;
        assert_err(&result, "action_disabled_in_phase");
    }

    #[tokio::test]
    async fn p080_clear_permanent_hold_rechecks_principal_locally() {
        let pool = seeded_pool().await;
        let result = RolloutClient::read_only(&pool, "test-readonly", None)
            .clear_hold(json!({
                "schema_version": "p080_clear_permanent_hold_request_v1",
                "target": acp_startup_target("run-001", "stage-001", "wi-001"),
                "operator_request_dedup_key": "dedup-key-001"
            }))
            .await;
        assert_err(&result, "unauthorized_missing_capability");
        assert_eq!(result["detail"]["required_capability"], "p080:clear_permanent_hold");
    }

    #[tokio::test]
    async fn p080_diagnose_only_redacts_bearer_token_in_readback() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let (r, s, w) = ("00000000-0000-0000-0000-000000000003", "s-secret", "00000000-0000-0000-0000-000000000004");
        let now = chrono::Utc::now().to_rfc3339();
        insert_readback_row(
            &pool, r, s, w, "acp_startup_stale",
            readback_v1_json(r, s, w, "acp_startup_stale", "stale_suspected", "diagnose_only", "rollout_disabled", &now, "valid", "none", "not_applicable", "Bearer sk-proj-abc123secrettoken9876", None, None),
        ).await;

        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target(r, s, w),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["schema_version"], "p080_reconcile_response_v1");
        let op_msg = result["readback"]["operator_message"].as_str().unwrap_or("");
        assert_eq!(op_msg, "[redacted]");
        assert!(!op_msg.contains("sk-proj"));
    }

    #[tokio::test]
    async fn p080_diagnose_only_strips_forbidden_keys() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let (r, s, w) = ("00000000-0000-0000-0000-000000000005", "s-key", "00000000-0000-0000-0000-000000000006");
        let mut rb = readback_v1_json(r, s, w, "acp_startup_stale", "stale_suspected", "diagnose_only", "rollout_disabled", &chrono::Utc::now().to_rfc3339(), "valid", "none", "not_applicable", "", None, None);
        rb["_internal_token"] = json!("super-secret-value");
        rb["provider_api_key"] = json!("FORBIDDEN_KEY=shouldnotappear");
        insert_readback_row(&pool, r, s, w, "acp_startup_stale", rb).await;

        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target(r, s, w),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["schema_version"], "p080_reconcile_response_v1");
        assert!(result["readback"]["_internal_token"].is_null());
        assert!(result["readback"]["provider_api_key"].is_null());
    }

    #[tokio::test]
    async fn p080_diagnose_only_preserves_public_safe_hash_and_repair_key() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let (r, s, w) = ("00000000-0000-0000-0000-000000000105", "s-public-safe", "00000000-0000-0000-0000-000000000106");
        let marker_hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let repair_key = "p080-rik-0123456789abcdef01234567";
        insert_readback_row(
            &pool, r, s, w, "acp_startup_stale",
            readback_v1_json(r, s, w, "acp_startup_stale", "stale_suspected", "diagnose_only", "rollout_disabled", &chrono::Utc::now().to_rfc3339(), "valid", "none", "not_applicable", "diagnostic hash/key should remain readable", Some(marker_hash), Some(repair_key)),
        ).await;

        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target(r, s, w),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["schema_version"], "p080_reconcile_response_v1");
        assert_eq!(result["readback"]["evidence_marker_hash"], marker_hash);
        assert_eq!(result["readback"]["repair_idempotency_key"], repair_key);
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_nested_object_in_allowed_field() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let mut rb = readback_v1_json("r-tamper", "s-tamper", "w-tamper", "acp_startup_stale", "stale_suspected", "diagnose_only", "rollout_disabled", &chrono::Utc::now().to_rfc3339(), "valid", "none", "not_applicable", "", None, None);
        rb["operator_message"] = json!({"principal_id": "super-secret-id", "argv": ["/bin/sh"]});
        insert_readback_row(&pool, "r-tamper", "s-tamper", "w-tamper", "acp_startup_stale", rb).await;

        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({"schema_version": "p080_diagnostics_get_request_v1"}))
            .await;
        assert_eq!(result["schema_version"], "p080_diagnostics_get_response_v1");
        let readback = &result["items"].as_array().unwrap()[0]["readback"];
        assert_eq!(readback["projection_integrity"], "tamper_detected");
        assert!(readback["operator_message"].as_object().is_none());
        let op_msg = readback["operator_message"].as_str().unwrap_or("");
        assert!(!op_msg.contains("super-secret-id") && !op_msg.contains("argv"));
    }

    #[tokio::test]
    async fn p080_read_only_operator_can_call_diagnose_only() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let client = RolloutClient::read_only(&pool, "ro-operator", Some(vec!["00000000-0000-0000-0000-000000000007"]));
        let result = client.reconcile(json!({
            "schema_version": "p080_reconcile_request_v1",
            "target": acp_startup_target("00000000-0000-0000-0000-000000000007", "stage-ro-01", "00000000-0000-0000-0000-000000000008"),
            "requested_action": "diagnose_only"
        })).await;
        assert_eq!(result["schema_version"], "p080_reconcile_response_v1");
        assert_eq!(result["decision"], "diagnosed");
    }

    #[tokio::test]
    async fn p080_read_only_operator_rejected_for_repair_if_safe() {
        let pool = seeded_pool().await;
        let result = RolloutClient::read_only(&pool, "ro-operator", None)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-ro-02", "stage-ro-02", "wi-ro-02"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-ro-02"
            }))
            .await;
        assert_err(&result, "unauthorized_missing_capability");
        assert_eq!(result["detail"]["required_capability"], "p080:repair");
    }

    #[tokio::test]
    async fn p080_read_only_operator_cannot_infer_live_disable_state() {
        let pool = seeded_pool().await;
        sqlx::query("UPDATE p080_rollout_control_v1 SET enabled = 1 WHERE class = 'live_disable'").execute(&pool).await.unwrap();
        let result = RolloutClient::read_only(&pool, "ro-operator", None)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-ro-sec002", "stage-ro-sec002", "wi-ro-sec002"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-ro-sec002"
            }))
            .await;
        assert_eq!(result["code"], "unauthorized_missing_capability");
        assert_ne!(result["code"], "live_disabled");
    }

    #[tokio::test]
    async fn p080_scoped_read_only_operator_diagnose_only_unauthorized_run_id_hides_live_disable() {
        let pool = seeded_pool().await;
        sqlx::query("UPDATE p080_rollout_control_v1 SET enabled = 1 WHERE class = 'live_disable'").execute(&pool).await.unwrap();
        let result = RolloutClient::read_only(&pool, "ro-operator-scoped", Some(vec!["run-authorized"]))
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-unauthorized", "stage-sec", "wi-sec"),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["code"], "unauthorized_missing_capability");
        assert_ne!(result["code"], "live_disabled");
    }

    #[tokio::test]
    async fn p080_scoped_read_only_operator_diagnose_only_unauthorized_run_id_hides_detection_state() {
        let pool = seeded_pool().await;
        let result = RolloutClient::read_only(&pool, "ro-operator-scoped2", Some(vec!["run-authorized"]))
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": target("run-unauthorized", "stage-sec", "wi-sec", "warmup_pending"),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["code"], "unauthorized_missing_capability");
        assert_ne!(result["code"], "rollout_disabled");
    }

    #[tokio::test]
    async fn p080_diagnose_only_missing_run_id_returns_invalid_field() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": { "stage_id": "stage-001", "work_item_id": "wi-001", "stale_class": "acp_startup_stale" },
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["code"], "invalid_field");
        assert_eq!(result["detail"]["field_path"], "target.run_id");
    }

    #[tokio::test]
    async fn p080_diagnose_only_unknown_stale_class_returns_invalid_field() {
        let pool = seeded_pool().await;
        enable_detection_only(&pool).await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": target("00000000-0000-0000-0000-000000000001", "stage-001", "00000000-0000-0000-0000-000000000002", "not_a_valid_class"),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["code"], "invalid_field");
        assert_eq!(result["detail"]["field_path"], "target.stale_class");
    }

    #[tokio::test]
    async fn p080_repair_if_safe_rollout_disabled_returns_rollout_disabled() {
        let pool = seeded_pool().await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-p2-01", "stage-p2-01", "wi-p2-01"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-p2-01"
            }))
            .await;
        assert_err(&result, "class_disabled");
        assert_eq!(result["detail"]["rollout_disablement"], "class_disabled");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_cursor_pages_forward() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_stale_readback(&pool, "run-page-01", "stage-page-01", "wi-page-01").await;
        insert_stale_readback(&pool, "run-page-02", "stage-page-02", "wi-page-02").await;

        let client = RolloutClient::operator(&pool);
        let first = client.diagnostics(json!({ "schema_version": "p080_diagnostics_get_request_v1", "page_size": 1 })).await;
        assert_eq!(first["items"].as_array().unwrap().len(), 1);
        assert_eq!(first["page_info"]["has_next_page"], true);
        let cursor = first["page_info"]["next_cursor"].as_str().expect("next cursor").to_string();

        let second = client.diagnostics(json!({ "schema_version": "p080_diagnostics_get_request_v1", "page_size": 1, "cursor": cursor })).await;
        assert_eq!(second["items"].as_array().unwrap().len(), 1);
        assert_eq!(second["page_info"]["has_next_page"], false);
        assert_ne!(first["items"][0]["readback"]["run_id"], second["items"][0]["readback"]["run_id"]);
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_malformed_cursor() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({ "schema_version": "p080_diagnostics_get_request_v1", "cursor": "not-valid-hex" }))
            .await;
        assert_err(&result, "invalid_cursor");
        assert_eq!(result["detail"]["cursor_reason"], "malformed");
    }

    fn forged_cursor(cursor_scope: &str, tool_name: &str) -> String {
        let payload = json!({
            "cursor_version": 1,
            "cursor_scope": cursor_scope,
            "tool_name": tool_name,
            "filter_hash": "aaaa",
            "projection_generation": 1,
            "offset": 0,
            "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()
        });
        URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes())
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_cross_surface_cursor_with_filter_changed() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({
                "schema_version": "p080_diagnostics_get_request_v1",
                "cursor": forged_cursor("graphql", "p080.diagnostics.get.v1")
            }))
            .await;
        assert_err(&result, "invalid_cursor");
        assert_eq!(result["detail"]["cursor_reason"], "filter_changed");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_wrong_tool_cursor_with_filter_changed() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({
                "schema_version": "p080_diagnostics_get_request_v1",
                "cursor": forged_cursor("mcp", "p080.reconcile.request.v1")
            }))
            .await;
        assert_err(&result, "invalid_cursor");
        assert_eq!(result["detail"]["cursor_reason"], "filter_changed");
    }

    #[tokio::test]
    async fn p080_repair_if_safe_rollout_enabled_stale_returns_diagnosed() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "acp_startup_stale").await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_stale_readback(&pool, "run-p2-02", "stage-p2-02", "wi-p2-02").await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-p2-02", "stage-p2-02", "wi-p2-02"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-p2-02"
            }))
            .await;
        assert_eq!(result["schema_version"], "p080_reconcile_response_v1");
        assert_eq!(result["decision"], "race_aborted");
    }

    #[tokio::test]
    async fn p080_repair_if_safe_phase2_requeues_acp_startup_stale() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_2", 2).await;
        insert_running_invoke_agent_for_repair(&pool, "run-p080-mcp-repair", "stage-p080-mcp-repair", "work-p080-mcp-repair").await;

        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-p080-mcp-repair", "stage-p080-mcp-repair", "work-p080-mcp-repair"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-p080-mcp-repair"
            }))
            .await;
        assert_eq!(result["schema_version"], "p080_reconcile_response_v1");
        assert_eq!(result["decision"], "repaired");
        assert_eq!(result["readback"]["running_truth"], "stale_repaired");
        assert_eq!(result["readback"]["repair_action"], "acp_session_reset");

        let work_status: String = sqlite_fixture::scalar!(&pool, "SELECT status FROM work_items WHERE id = 'work-p080-mcp-repair'");
        assert_eq!(work_status, "pending");
        let agent_status: String = sqlite_fixture::scalar!(&pool, "SELECT status FROM agent_executions WHERE id = 'agent-exec-work-p080-mcp-repair'");
        assert_eq!(agent_status, "cancelled");
        let dedup_count: i64 = sqlite_fixture::scalar!(
            &pool,
            "SELECT COUNT(*) FROM p080_operator_request_dedup_v1 WHERE operator_request_dedup_key = 'dedup-p080-mcp-repair' AND response_json LIKE '%\"decision\":\"repaired\"%'",
        );
        assert_eq!(dedup_count, 1);
    }

    #[test]
    fn p080_tool_specs_publish_closed_input_output_error_schemas() {
        let specs = tool_specs();
        let mut names = std::collections::HashSet::new();
        for spec in specs {
            names.insert(spec.name.clone());
            assert_eq!(spec.input_schema["additionalProperties"], false);
            let serialized = spec.output_schema.as_ref().expect("output_schema").to_string();
            assert!(serialized.contains("\"additionalProperties\":false"));
            assert!(serialized.contains("p080_error_response_v1"));
            assert!(serialized.contains("p080_readback_v1"));
            assert!(
                serialized.contains("acp_startup_stale")
                    && serialized.contains("scheduler_ownership_drift")
                    && serialized.contains("helper_orphan_drift")
                    && serialized.contains("release_side_effect_drift")
            );
        }
        for expected in ["p080.diagnostics.get.v1", "p080.reconcile.request.v1", "p080.clear_permanent_hold.v1"] {
            assert!(names.contains(expected), "missing P080 tool spec {expected}");
        }
    }

    #[tokio::test]
    async fn p080_repair_if_safe_dedup_replay_returns_same_response() {
        let pool = seeded_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_2", 2).await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_running_invoke_agent_for_repair(&pool, "run-p2-03", "stage-p2-03", "wi-p2-03").await;

        let client = RolloutClient::operator(&pool);
        let req = json!({
            "schema_version": "p080_reconcile_request_v1",
            "target": acp_startup_target("run-p2-03", "stage-p2-03", "wi-p2-03"),
            "requested_action": "repair_if_safe",
            "operator_request_dedup_key": "dedup-p2-03"
        });
        let first = client.reconcile(req.clone()).await;
        assert_eq!(first["schema_version"], "p080_reconcile_response_v1");
        assert_eq!(first["decision"], "repaired");
        assert_eq!(client.reconcile(req).await, first);

        let repaired_events: i64 = sqlite_fixture::scalar!(
            &pool,
            "SELECT COUNT(*) FROM p080_reconciliation_events_v1 WHERE run_id='run-p2-03' AND work_item_id='wi-p2-03' AND decision='repaired'",
        );
        assert_eq!(repaired_events, 1);
    }

    #[tokio::test]
    async fn p080_diagnose_only_populates_repair_predicate_hash_for_stale_row() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let (r, s, w) = ("00000000-0000-0000-0000-000000080201", "stage-predicate-read-01", "00000000-0000-0000-0000-000000080202");
        insert_running_invoke_agent_for_repair_class(&pool, r, s, w, "scheduler_ownership_drift").await;

        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": target(r, s, w, "scheduler_ownership_drift"),
                "requested_action": "diagnose_only"
            }))
            .await;
        assert_eq!(result["decision"], "diagnosed");
        let marker = result["readback"]["evidence_marker_hash"].as_str().expect("predicate hash");
        assert_eq!(marker.len(), 64);
        assert!(marker.bytes().all(|b| b.is_ascii_hexdigit()));
        let expected = db::repos::p080::compute_repair_predicate_hash(&pool, r, s, w, "scheduler_ownership_drift").await.unwrap();
        assert_eq!(marker, expected);
    }

    #[tokio::test]
    async fn p080_repair_if_safe_scheduler_ownership_drift_requeues_in_phase3() {
        let pool = seeded_pool().await;
        enable_rollout_class_with_phase(&pool, "scheduler_ownership_drift", "phase_3", 3).await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_running_invoke_agent_for_repair_class(&pool, "run-sched-01", "stage-sched-01", "wi-sched-01", "scheduler_ownership_drift").await;

        let predicate_hash = db::repos::p080::compute_repair_predicate_hash(&pool, "run-sched-01", "stage-sched-01", "wi-sched-01", "scheduler_ownership_drift").await.unwrap();
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": target("run-sched-01", "stage-sched-01", "wi-sched-01", "scheduler_ownership_drift"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-sched-01",
                "expected_predicate_hash": predicate_hash
            }))
            .await;
        assert_eq!(result["schema_version"], "p080_reconcile_response_v1");
        assert_eq!(result["decision"], "repaired");
        assert_eq!(result["readback"]["stale_class"], "scheduler_ownership_drift");
        assert_eq!(result["readback"]["repair_action"], "scheduler_lease_reclaim");
        assert_eq!(result["readback"]["running_truth"], "stale_repaired");

        let payload_json: String = sqlite_fixture::scalar!(&pool, "SELECT payload_json FROM work_items WHERE id = 'wi-sched-01'");
        let payload: Value = serde_json::from_str(&payload_json).unwrap();
        assert_eq!(payload["p080_reconciliation"]["stale_class"], "scheduler_ownership_drift");
        assert_eq!(payload["p080_reconciliation"]["reason"], "p080_scheduler_ownership_drift_repair");

        let event: (String, String, String) = sqlx::query_as(
            "SELECT stale_class, repair_action, decision FROM p080_reconciliation_events_v1 WHERE run_id = 'run-sched-01' AND work_item_id = 'wi-sched-01'",
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(event, ("scheduler_ownership_drift".into(), "scheduler_lease_reclaim".into(), "repaired".into()));
    }

    #[tokio::test]
    async fn p080_repair_if_safe_scheduler_ownership_drift_phase2_rejects_before_mutation() {
        let pool = seeded_pool().await;
        enable_rollout_class_with_phase(&pool, "scheduler_ownership_drift", "phase_2", 2).await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_running_invoke_agent_for_repair_class(&pool, "run-sched-02", "stage-sched-02", "wi-sched-02", "scheduler_ownership_drift").await;

        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": target("run-sched-02", "stage-sched-02", "wi-sched-02", "scheduler_ownership_drift"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-sched-02"
            }))
            .await;
        assert_err(&result, "rollout_disabled");
        assert_eq!(result["detail"]["rollout_disablement"], "phase_not_reached");
        let status: String = sqlite_fixture::scalar!(&pool, "SELECT status FROM work_items WHERE id = 'wi-sched-02'");
        assert_eq!(status, "running");
        let dedup_count: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_operator_request_dedup_v1 WHERE operator_request_dedup_key = 'dedup-sched-02'");
        assert_eq!(dedup_count, 0);
    }

    #[tokio::test]
    async fn p080_repair_if_safe_predicate_hash_changes_when_work_item_witness_changes() {
        let pool = seeded_pool().await;
        enable_rollout_class_with_phase(&pool, "scheduler_ownership_drift", "phase_3", 3).await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_running_invoke_agent_for_repair_class(&pool, "run-predicate-witness-01", "stage-predicate-witness-01", "wi-predicate-witness-01", "scheduler_ownership_drift").await;

        let stale_hash = db::repos::p080::compute_repair_predicate_hash(&pool, "run-predicate-witness-01", "stage-predicate-witness-01", "wi-predicate-witness-01", "scheduler_ownership_drift").await.unwrap();
        sqlite_fixture::execute!(&pool, "UPDATE work_items SET status = 'pending' WHERE id = 'wi-predicate-witness-01'");

        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": target("run-predicate-witness-01", "stage-predicate-witness-01", "wi-predicate-witness-01", "scheduler_ownership_drift"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-predicate-witness-01",
                "expected_predicate_hash": stale_hash
            }))
            .await;
        assert_err(&result, "predicate_revalidation_failed");
        assert_ne!(result["detail"]["actual_predicate_hash"], stale_hash);
        let dedup_count: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_operator_request_dedup_v1 WHERE operator_request_dedup_key = 'dedup-predicate-witness-01'");
        assert_eq!(dedup_count, 0);
    }

    #[tokio::test]
    async fn p080_repair_if_safe_dedup_conflict_returns_idempotency_conflict() {
        let pool = seeded_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_2", 2).await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_running_invoke_agent_for_repair(&pool, "run-fp-01", "stage-fp-01", "wi-fp-01").await;
        insert_running_invoke_agent_for_repair(&pool, "run-fp-02", "stage-fp-02", "wi-fp-02").await;

        let client = RolloutClient::operator(&pool);
        let dedup_key = "dedup-fp-conflict-01";
        let first = client.reconcile(json!({
            "schema_version": "p080_reconcile_request_v1",
            "target": acp_startup_target("run-fp-01", "stage-fp-01", "wi-fp-01"),
            "requested_action": "repair_if_safe",
            "operator_request_dedup_key": dedup_key
        })).await;
        assert_eq!(first["decision"], "repaired");

        let second = client.reconcile(json!({
            "schema_version": "p080_reconcile_request_v1",
            "target": acp_startup_target("run-fp-02", "stage-fp-02", "wi-fp-02"),
            "requested_action": "repair_if_safe",
            "operator_request_dedup_key": dedup_key
        })).await;
        assert_err(&second, "idempotency_conflict");
        let second_work_status: String = sqlite_fixture::scalar!(&pool, "SELECT status FROM work_items WHERE id = 'wi-fp-02'");
        assert_eq!(second_work_status, "running");
    }

    #[tokio::test]
    async fn p080_repair_if_safe_expected_predicate_hash_mismatch_rejects_before_mutation() {
        let pool = seeded_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_2", 2).await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_running_invoke_agent_for_repair(&pool, "run-predicate-01", "stage-predicate-01", "wi-predicate-01").await;

        let wrong_hash = p080_test_predicate_hash("run-predicate-01", "stage-predicate-01", "different-work-item");
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target("run-predicate-01", "stage-predicate-01", "wi-predicate-01"),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-predicate-mismatch-01",
                "expected_predicate_hash": wrong_hash
            }))
            .await;
        assert_err(&result, "predicate_revalidation_failed");
        let work_status: String = sqlite_fixture::scalar!(&pool, "SELECT status FROM work_items WHERE id = 'wi-predicate-01'");
        assert_eq!(work_status, "running");
        let dedup_count: i64 = sqlite_fixture::scalar!(&pool, "SELECT COUNT(*) FROM p080_operator_request_dedup_v1 WHERE operator_request_dedup_key = 'dedup-predicate-mismatch-01'");
        assert_eq!(dedup_count, 0);
    }

    async fn assert_phase1_rollout_disabled_before_dedup() {
        let pool = seeded_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_1", 1).await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_stale_readback(&pool, "run-fp-01", "stage-fp-01", "wi-fp-01").await;
        insert_stale_readback(&pool, "run-fp-02", "stage-fp-02", "wi-fp-02").await;

        let client = RolloutClient::operator(&pool);
        for (r, s, w) in [("run-fp-01", "stage-fp-01", "wi-fp-01"), ("run-fp-02", "stage-fp-02", "wi-fp-02")] {
            let res = client.reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "target": acp_startup_target(r, s, w),
                "requested_action": "repair_if_safe",
                "operator_request_dedup_key": "dedup-fp-conflict-01"
            })).await;
            assert_err(&res, "rollout_disabled");
        }
    }

    #[tokio::test]
    async fn p080_dedup_repair_phase1_returns_rollout_disabled() {
        assert_phase1_rollout_disabled_before_dedup().await;
    }

    #[tokio::test]
    async fn p080_repair_if_safe_phase1_rollout_disabled_before_dedup_replay() {
        assert_phase1_rollout_disabled_before_dedup().await;
    }

    #[tokio::test]
    async fn p080_repair_if_safe_phase1_rollout_disabled_before_fence_check() {
        let pool = db::pool::create_pool("sqlite::memory:").await.expect("in-memory pool");
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_1", 1).await;
        enable_rollout_class(&pool, "detection_only").await;
        sqlite_fixture::execute!(
            &pool,
            "INSERT OR REPLACE INTO p080_rollout_control_v1 (class, enabled, phase, generation, updated_at, updated_by_principal_id, reason)
             VALUES ('live_disable', 0, 'phase_0', 1, '2026-01-01T00:00:00Z', 'system', 'startup_seed')",
        );
        insert_stale_readback(&pool, "run-ld-01", "stage-ld-01", "wi-ld-01").await;

        let client = RolloutClient::operator(&pool);
        let req = json!({
            "schema_version": "p080_reconcile_request_v1",
            "target": acp_startup_target("run-ld-01", "stage-ld-01", "wi-ld-01"),
            "requested_action": "repair_if_safe",
            "operator_request_dedup_key": "dedup-ld-fence-01"
        });
        assert_eq!(client.reconcile(req.clone()).await["code"], "rollout_disabled");
        sqlx::query("UPDATE p080_rollout_control_v1 SET generation=2 WHERE class='live_disable'").execute(&pool).await.unwrap();
        assert_eq!(client.reconcile(req).await["code"], "rollout_disabled");
    }

    #[tokio::test]
    async fn sec_p080_med_001_read_only_operator_scoped_diagnostics_get_proceeds() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let result = RolloutClient::read_only(&pool, "ro-test", Some(vec!["run-scope-01"]))
            .diagnostics(json!({ "schema_version": "p080_diagnostics_get_request_v1", "filter": { "run_id": "run-scope-01" } }))
            .await;
        assert_eq!(result["schema_version"], "p080_diagnostics_get_response_v1");
        assert_eq!(result["items"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn sec_p080_high_001_read_only_operator_unscoped_diagnostics_get_rejected() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let client = RolloutClient::read_only(&pool, "ro-test", None);
        assert_eq!(client.diagnostics(json!({ "schema_version": "p080_diagnostics_get_request_v1", "filter": { "run_id": "run-scope-01" } })).await["code"], "unauthorized_missing_capability");
        assert_eq!(client.diagnostics(json!({ "schema_version": "p080_diagnostics_get_request_v1" })).await["code"], "unauthorized_missing_capability");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_unknown_top_level_field() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({ "schema_version": "p080_diagnostics_get_request_v1", "unknown_key": "value" }))
            .await;
        assert_eq!(result["code"], "unknown_field");
        assert_eq!(result["detail"]["field_path"], "unknown_key");
    }

    #[tokio::test]
    async fn p080_reconcile_request_rejects_unknown_top_level_field() {
        let pool = seeded_pool().await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "requested_action": "diagnose_only",
                "target": acp_startup_target("r1", "s1", "w1"),
                "injected_extra": "bad"
            }))
            .await;
        assert_eq!(result["code"], "unknown_field");
        assert_eq!(result["detail"]["field_path"], "injected_extra");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_unknown_nested_filter_field() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({
                "schema_version": "p080_diagnostics_get_request_v1",
                "filter": { "run_id": "run-1", "unexpected_nested": "bad" }
            }))
            .await;
        assert_eq!(result["code"], "unknown_field");
        assert_eq!(result["detail"]["field_path"], "filter.unexpected_nested");
    }

    #[tokio::test]
    async fn p080_reconcile_request_rejects_unknown_nested_target_field() {
        let pool = seeded_pool().await;
        let result = RolloutClient::operator(&pool)
            .reconcile(json!({
                "schema_version": "p080_reconcile_request_v1",
                "requested_action": "diagnose_only",
                "target": { "run_id": "r1", "stage_id": "s1", "work_item_id": "w1", "stale_class": "acp_startup_stale", "unexpected_nested": "bad" }
            }))
            .await;
        assert_eq!(result["code"], "unknown_field");
        assert_eq!(result["detail"]["field_path"], "target.unexpected_nested");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_invalid_filter_instead_of_broadening() {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        let result = RolloutClient::operator(&pool)
            .diagnostics(json!({ "schema_version": "p080_diagnostics_get_request_v1", "filter": { "run_id": "" } }))
            .await;
        assert_eq!(result["code"], "invalid_field");
        assert_eq!(result["detail"]["field_path"], "filter.run_id");
    }

    #[test]
    fn p080_resource_limits_use_proposal_vocabulary() {
        let mut deep = Value::Null;
        for _ in 0..33 {
            deep = json!({ "x": deep });
        }
        assert_eq!(check_p080_resource_limits(&deep, 0).unwrap()["code"], "json_depth_exceeded");
        let arr = Value::Array(vec![Value::Null; 501]);
        assert_eq!(check_p080_resource_limits(&arr, 0).unwrap()["code"], "array_length_exceeded");
        let long_str = Value::String("x".repeat(16385));
        assert_eq!(check_p080_resource_limits(&long_str, 0).unwrap()["code"], "string_too_large");
    }
}
