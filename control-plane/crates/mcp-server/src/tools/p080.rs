// boundary-no-op: internal mcp-server tool/schema builder deduplication; wire schemas and auth semantics unchanged
/// P080 Continuous Stale Execution Reconciliation — MCP tool handlers.
///
/// Three tools are registered:
///   p080.diagnostics.get.v1      — read-only diagnostics page (Phase 1+)
///   p080.reconcile.request.v1    — diagnose_only or repair_if_safe (Phase 1/2+)
///   p080.clear_permanent_hold.v1 — clear a permanent hold (Phase 5+)
///
/// rollout_control.set is Phase 2+ only; Phase 0/1 rollout changes use
/// the daemon-local seed path. The MCP tool is not registered here.
///
/// Phase 1: diagnostics.get.v1 classifies running executions and returns real
/// projection data. repair_if_safe and hold remain rollout_disabled.
/// clear_permanent_hold remains disabled until Phase 5.
use anyhow::Result;
use db::repos::p080::{
    is_valid_p080_repair_idempotency_key, sanitize_p080_identifier, sanitize_readback_string,
    strip_control_and_truncate, MAX_P080_IDENTIFIER_BYTES,
};
use domain::p080::{
    is_valid_readback_enum_field, readback_v1_json, P080CursorInvalidReason, P080ErrorCode,
    P080ExecutorReregistrationState, P080HoldReason, P080ProjectionIntegrity, P080RepairAction,
    P080RequestedAction, P080RolloutDisablement, P080RunningTruth, P080SideEffectStatus,
    P080StaleClass, P080_READBACK_ALLOWED_KEYS,
};
use serde_json::{json, Value};
use sqlx::PgPool;

use crate::protocol::McpTool;

const DIAGNOSTICS_REQ_SCHEMA: &str = "p080_diagnostics_get_request_v1";
const DIAGNOSTICS_RESP_SCHEMA: &str = "p080_diagnostics_get_response_v1";
const RECONCILE_REQ_SCHEMA: &str = "p080_reconcile_request_v1";
const RECONCILE_RESP_SCHEMA: &str = "p080_reconcile_response_v1";
const CLEAR_HOLD_REQ_SCHEMA: &str = "p080_clear_permanent_hold_request_v1";
const CLEAR_HOLD_RESP_SCHEMA: &str = "p080_clear_permanent_hold_response_v1";
const ERROR_RESP_SCHEMA: &str = "p080_error_response_v1";
const READBACK_SCHEMA: &str = "p080_readback_v1";

fn str_enum(values: &[&str]) -> Value {
    json!({ "type": "string", "enum": values })
}

fn nullable_str_enum(values: &[&str]) -> Value {
    let mut vals: Vec<Option<&str>> = Vec::with_capacity(values.len() + 1);
    vals.push(None);
    vals.extend(values.iter().copied().map(Some));
    json!({ "type": ["string", "null"], "enum": vals })
}

fn closed_obj(required: Option<&[&str]>, properties: Value) -> Value {
    let mut obj = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": properties
    });
    if let Some(req) = required {
        obj["required"] = json!(req);
    }
    obj
}

fn p080_target_schema() -> Value {
    closed_obj(
        Some(&["run_id", "stage_id", "work_item_id", "stale_class"]),
        json!({
            "run_id": { "type": "string" },
            "stage_id": { "type": "string" },
            "work_item_id": { "type": "string" },
            "stale_class": str_enum(P080StaleClass::WIRE)
        }),
    )
}

fn p080_readback_schema() -> Value {
    closed_obj(
        Some(&[
            "schema_version", "run_id", "stage_id", "work_item_id", "stale_class",
            "running_truth", "repair_action", "hold_reason", "projection_updated_at",
            "projection_integrity", "executor_reregistration_state", "rollout_disablement",
            "side_effect_status", "operator_message", "evidence_marker_hash",
            "repair_idempotency_key",
        ]),
        json!({
            "schema_version": str_enum(&[READBACK_SCHEMA]),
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
        Some(&["schema_version", "code", "message", "detail"]),
        json!({
            "schema_version": str_enum(&[ERROR_RESP_SCHEMA]),
            "code": str_enum(P080ErrorCode::WIRE),
            "message": { "type": "string" },
            "detail": closed_obj(
                None,
                json!({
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
                    "rollout_disablement": str_enum(&P080RolloutDisablement::WIRE[1..])
                }),
            )
        }),
    )
}

fn p080_ok_or_err_schema(required: &[&str], properties: Value) -> Value {
    json!({
        "oneOf": [
            closed_obj(Some(required), properties),
            p080_error_response_schema()
        ]
    })
}

fn p080_action_output_schema(resp_version: &str, decisions: &[&str]) -> Value {
    p080_ok_or_err_schema(
        &["schema_version", "decision", "event_id", "operator_message", "readback"],
        json!({
            "schema_version": str_enum(&[resp_version]),
            "decision": str_enum(decisions),
            "event_id": { "type": ["string", "null"] },
            "operator_message": { "type": "string" },
            "readback": p080_readback_schema()
        }),
    )
}

pub fn tool_specs() -> Vec<McpTool> {
    let diag_out = p080_ok_or_err_schema(
        &["schema_version", "items", "page_info", "projection_integrity"],
        json!({
            "schema_version": str_enum(&[DIAGNOSTICS_RESP_SCHEMA]),
            "items": {
                "type": "array",
                "items": closed_obj(
                    Some(&["readback", "last_repair_event_id", "last_event_at", "recurrence_epoch"]),
                    json!({
                        "readback": p080_readback_schema(),
                        "last_repair_event_id": { "type": ["string", "null"] },
                        "last_event_at": { "type": ["string", "null"] },
                        "recurrence_epoch": { "type": "integer" }
                    }),
                )
            },
            "page_info": closed_obj(
                Some(&["next_cursor", "cursor_version", "cursor_expires_at", "has_next_page", "total_count_exact"]),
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
    );
    let schema_ver_prop = |ver: &str| json!({ "type": "string", "description": format!("Must be \"{ver}\".") });
    let op_msg_prop = || json!({ "type": "string", "description": "Optional operator note (NFC, ≤240 bytes post-redaction)." });
    vec![
        McpTool {
            name: "p080.diagnostics.get.v1".to_string(),
            description:
                "Read-only page of stale execution diagnostics. Returns p080_readback_v1 items \
                 with running-truth classification, hold reasons, and projection integrity. \
                 Requires p080:diagnostics capability."
                    .to_string(),
            input_schema: closed_obj(
                None,
                json!({
                    "schema_version": schema_ver_prop(DIAGNOSTICS_REQ_SCHEMA),
                    "filter": closed_obj(
                        None,
                        json!({
                            "run_id":        { "type": ["string", "null"] },
                            "stage_id":      { "type": ["string", "null"] },
                            "work_item_id":  { "type": ["string", "null"] },
                            "stale_class":   nullable_str_enum(P080StaleClass::WIRE),
                            "hold_reason":   nullable_str_enum(P080HoldReason::WIRE),
                            "include_recent_repaired": { "type": "boolean" }
                        }),
                    ),
                    "page_size": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 200,
                        "description": "Items per page (default 50)."
                    },
                    "cursor": {
                        "type": ["string", "null"],
                        "description": "Opaque p080_cursor_v1 base64url continuation cursor."
                    },
                    "request_total_count": {
                        "type": "boolean",
                        "description": "When true, attempt exact total_count_exact (may be null if budget exceeded)."
                    }
                }),
            ),
            output_schema: Some(diag_out),
        },
        McpTool {
            name: "p080.reconcile.request.v1".to_string(),
            description:
                "Request reconciliation for a specific stale execution tuple. \
                 diagnose_only is always available; repair_if_safe requires p080:repair \
                 capability and an active rollout phase. Idempotent via operator_request_dedup_key."
                    .to_string(),
            input_schema: closed_obj(
                Some(&["schema_version", "target", "requested_action"]),
                json!({
                    "schema_version": schema_ver_prop(RECONCILE_REQ_SCHEMA),
                    "target": p080_target_schema(),
                    "requested_action": {
                        "type": "string",
                        "enum": P080RequestedAction::WIRE,
                        "description": "diagnose_only: no writes; repair_if_safe: active repair if rollout allows; hold: reserved."
                    },
                    "operator_request_dedup_key": {
                        "type": "string",
                        "maxLength": 128,
                        "description": "Required for repair_if_safe and hold. Forbidden for diagnose_only."
                    },
                    "operator_message": op_msg_prop(),
                    "expected_predicate_hash": {
                        "type": ["string", "null"],
                        "description": "Optional sha256 hex of expected predicate snapshot."
                    }
                }),
            ),
            output_schema: Some(p080_action_output_schema(
                RECONCILE_RESP_SCHEMA,
                &["diagnosed", "repaired", "race_aborted", "held", "delegated", "cleared"],
            )),
        },
        McpTool {
            name: "p080.clear_permanent_hold.v1".to_string(),
            description:
                "Clear a permanent hold on a stale execution after manual operator verification. \
                 Enabled only in Phase 5. Requires p080:clear_permanent_hold capability."
                    .to_string(),
            input_schema: closed_obj(
                Some(&["schema_version", "target", "operator_request_dedup_key"]),
                json!({
                    "schema_version": schema_ver_prop(CLEAR_HOLD_REQ_SCHEMA),
                    "target": p080_target_schema(),
                    "operator_request_dedup_key": {
                        "type": "string",
                        "maxLength": 128
                    },
                    "operator_message": op_msg_prop()
                }),
            ),
            output_schema: Some(p080_action_output_schema(
                CLEAR_HOLD_RESP_SCHEMA,
                &["cleared", "race_aborted"],
            )),
        },
    ]
}

pub async fn execute(
    tool_name: &str,
    params: serde_json::Value,
    pool: &PgPool,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    // SEC-HIGH-002 fix: do NOT check live_disable here.
    // Each handler checks live_disable AFTER schema/action extraction and
    // action-level capability checks, per the approved auth-before-rollout
    // ordering (proposal lines 131-139). This prevents unauthorized callers
    // from inferring rollout-control state through the error code they receive.
    let result = match tool_name {
        "p080.diagnostics.get.v1" => handle_diagnostics_get(params, pool, principal).await,
        "p080.reconcile.request.v1" => handle_reconcile_request(params, pool, principal).await,
        "p080.clear_permanent_hold.v1" => {
            handle_clear_permanent_hold(params, pool, principal).await
        }
        _ => Err(anyhow::anyhow!("Unknown p080 tool: {tool_name}")),
    };

    // Emit P080 operational metrics based on response code (proposal §7).
    if let Ok(ref val) = result {
        if let Some(code) = val.get("code").and_then(|c| c.as_str()) {
            match code {
                "unauthorized_missing_capability" | "unauthenticated" => {
                    // Labels: tool_name + missing_capability (from detail.required_capability).
                    let missing_cap = val
                        .get("detail")
                        .and_then(|d| d.get("required_capability"))
                        .and_then(|c| c.as_str())
                        .unwrap_or("unknown");
                    db::metrics::increment_counter_with_label(
                        "p080_mcp_unauthorized_missing_capability_total",
                        &format!("tool_name={tool_name},missing_capability={missing_cap}"),
                    );
                }
                "action_disabled_in_phase"
                | "class_disabled"
                | "rollout_disabled"
                | "live_disabled" => {
                    // Label: action (p080_requested_action enum from detail.requested_action).
                    let action = val
                        .get("detail")
                        .and_then(|d| d.get("requested_action"))
                        .and_then(|a| a.as_str())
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

/// Check the live_disable rollout-control row and return an error if it is
/// active or absent. Must be called AFTER action-level authorization checks.
///
/// Returns `Ok(None)` when the caller may proceed.
/// Returns `Ok(Some(err))` when live_disable is on or the row is missing.
/// Returns `Err(_)` on DB failure.
async fn check_live_disable(
    pool: &PgPool,
    _tool_name: &str,
) -> Result<Option<Value>> {
    let live_disabled = |msg: &str| {
        Ok(Some(p080_error_detail(
            "live_disabled",
            msg,
            json!({ "rollout_disablement": "live_disabled" }),
            None,
        )))
    };
    match db::repos::p080::get_rollout_control(pool, "live_disable").await {
        Ok(Some(row)) if row.enabled => {
            live_disabled("P080 reconciliation is globally disabled (live_disable active)")
        }
        Ok(Some(_)) => Ok(None), // row present and disabled → caller may proceed
        Ok(None) => live_disabled(
            "P080 rollout-control row (live_disable) is absent; refusing to dispatch (fail-closed)",
        ),
        Err(_) => Ok(Some(p080_error_detail(
            "internal_error",
            "failed to read live_disable rollout control; refusing to dispatch",
            json!({ "retry_after": null }),
            None,
        ))),
    }
}

fn check_schema_version(params: &Value, expected: &'static str) -> Option<Value> {
    match params["schema_version"].as_str() {
        Some(v) if v == expected => None,
        Some(v) => Some(p080_error_detail(
            "unsupported_version",
            &format!("schema_version must be \"{expected}\""),
            json!({
                "requested_schema_version": v,
                "accepted_schema_versions": [expected]
            }),
            None,
        )),
        None => Some(p080_error_detail(
            "unsupported_version",
            &format!("schema_version is required; must be \"{expected}\""),
            json!({
                "requested_schema_version": null,
                "accepted_schema_versions": [expected]
            }),
            None,
        )),
    }
}

async fn check_detection_enabled(
    pool: &PgPool,
    message: &str,
    detail: Value,
) -> Option<Value> {
    let enabled = matches!(
        db::repos::p080::get_rollout_control(pool, "detection_only").await,
        Ok(Some(row)) if row.enabled
    );
    (!enabled).then(|| p080_error_detail("rollout_disabled", message, detail, None))
}

fn check_run_scope(
    principal: &auth::Principal,
    run_id: Option<&str>,
    message: &str,
) -> Option<Value> {
    auth::check_p080_run_scope(principal, run_id).err().map(|_| {
        p080_error_detail(
            "unauthorized_missing_capability",
            message,
            json!({ "required_capability": "p080:diagnostics" }),
            None,
        )
    })
}

fn require_target_field(
    target: &Value,
    field: &str,
    validator: fn(&str) -> Option<String>,
    message: &str,
) -> Result<String, Value> {
    target[field].as_str().and_then(validator).ok_or_else(|| {
        p080_error_detail(
            "invalid_field",
            message,
            json!({ "field_path": format!("target.{field}") }),
            None,
        )
    })
}

fn check_max_len(params: &Value, field: &str, max_len: usize, code: &str) -> Option<Value> {
    let val = params[field].as_str()?;
    (val.len() > max_len).then(|| {
        p080_error_detail(
            code,
            &format!("{field} exceeds maximum length of {max_len} bytes"),
            json!({ "field_path": field, "limit": max_len, "observed": val.len() }),
            None,
        )
    })
}

/// P080 argument resource limits (proposal §5 resource-limit vocabulary).
/// Checked on the already-parsed Value; prevents oversized inputs from reaching DB.
/// Duplicate-key rejection requires raw-byte interception (Phase 2+ work).
const P080_MAX_DEPTH: usize = 32;
const P080_MAX_ARRAY_LEN: usize = 500;
const P080_MAX_STRING_BYTES: usize = 16384; // 16 KiB

fn check_p080_resource_limits(
    value: &serde_json::Value,
    depth: usize,
) -> Option<serde_json::Value> {
    if depth > P080_MAX_DEPTH {
        return Some(p080_error_detail(
            "json_depth_exceeded",
            &format!("JSON nesting depth exceeds limit of {P080_MAX_DEPTH}"),
            serde_json::json!({ "limit": P080_MAX_DEPTH, "observed": depth }),
            None,
        ));
    }
    match value {
        serde_json::Value::Object(map) => {
            for v in map.values() {
                if let Some(err) = check_p080_resource_limits(v, depth + 1) {
                    return Some(err);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            if arr.len() > P080_MAX_ARRAY_LEN {
                return Some(p080_error_detail(
                    "array_length_exceeded",
                    &format!(
                        "array length {len} exceeds limit of {P080_MAX_ARRAY_LEN}",
                        len = arr.len()
                    ),
                    serde_json::json!({ "limit": P080_MAX_ARRAY_LEN, "observed": arr.len() }),
                    None,
                ));
            }
            for v in arr {
                if let Some(err) = check_p080_resource_limits(v, depth + 1) {
                    return Some(err);
                }
            }
        }
        serde_json::Value::String(s) => {
            if s.len() > P080_MAX_STRING_BYTES {
                return Some(p080_error_detail(
                    "string_too_large",
                    &format!(
                        "string value length {} exceeds limit of {P080_MAX_STRING_BYTES} bytes",
                        s.len()
                    ),
                    serde_json::json!({ "limit": P080_MAX_STRING_BYTES, "observed": s.len() }),
                    None,
                ));
            }
        }
        _ => {}
    }
    None
}

async fn handle_diagnostics_get(
    params: serde_json::Value,
    pool: &PgPool,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    // SEC-P080-MED-001: resource limits enforced first, before schema or auth checks.
    if let Some(err) = check_p080_resource_limits(&params, 0) {
        return Ok(err);
    }

    // schema_version is required (strict enforcement per P080 §5.1).
    // Schema extraction runs before live_disable per proposal lines 131-139.
    if let Some(err) = check_schema_version(&params, DIAGNOSTICS_REQ_SCHEMA) {
        return Ok(err);
    }

    // SEC-P080-MED-001: closed-schema enforcement before live_disable.
    const DIAGNOSTICS_GET_ALLOWED_FIELDS: &[&str] = &[
        "schema_version",
        "filter",
        "page_size",
        "cursor",
        "request_total_count",
    ];
    if let Some(err) = check_unknown_fields(&params, DIAGNOSTICS_GET_ALLOWED_FIELDS) {
        return Ok(err);
    }
    // SEC-P080-MED-002: validate nested 'filter' object against its closed schema.
    const FILTER_ALLOWED_FIELDS: &[&str] = &[
        "run_id",
        "stage_id",
        "work_item_id",
        "stale_class",
        "hold_reason",
        "include_recent_repaired",
    ];
    if let Some(err) = check_unknown_nested_fields(&params, "filter", FILTER_ALLOWED_FIELDS) {
        return Ok(err);
    }

    // SEC-P080-002: filter extraction and run-scope auth BEFORE rollout gate checks
    // so unauthorized callers cannot infer rollout state through error codes.
    // SEC-P080-MED-003: extract_filter returns Err if a filter field is present but invalid.
    let filter = match extract_filter(&params) {
        Ok(f) => f,
        Err(err) => return Ok(err),
    };

    // SEC-P080-HIGH-001: server-derived auth-scoped visibility (fail-closed).
    // check_p080_run_scope rejects restricted principals (Agent/ReadOnlyOperator) that
    // have no run_scope configured, preventing cross-run disclosure via caller-supplied run_id.
    if let Some(err) = check_run_scope(
        principal,
        filter.run_id.as_deref(),
        "p080:diagnostics capability required; run_scope must include the requested run_id",
    ) {
        return Ok(err);
    }

    // Rollout gate checks run AFTER run-scope auth is established.
    if let Some(err) = check_live_disable(pool, "p080.diagnostics.get.v1").await? {
        return Ok(err);
    }

    // Gate on the stable detection_only rollout-control row.
    // diagnostics.get must not expose stale projections when detection_only is disabled.
    if let Some(err) = check_detection_enabled(
        pool,
        "p080.diagnostics.get.v1 requires detection_only to be enabled",
        json!({ "rollout_disablement": "class_disabled" }),
    )
    .await
    {
        return Ok(err);
    }

    // include_recent_repaired is extracted inside extract_filter and stored on the filter.
    let include_recent_repaired = filter.include_recent_repaired;

    // Compute filter hash for cursor binding.  Includes cursor_scope + tool_name +
    // include_recent_repaired to prevent cross-surface and cross-preference cursor
    // replay (P080-SEC-MED-001).
    let filter_hash = compute_p080_filter_hash(
        &filter,
        P080_MCP_CURSOR_SCOPE,
        P080_MCP_TOOL_NAME,
        include_recent_repaired,
    );

    // Fetch current projection_generation before pagination so:
    // (a) cursor decoder can validate the cursor was issued at the same generation, and
    // (b) cursor encoder can embed the current generation for future invalidation checks.
    let current_projection_generation =
        db::repos::p080::get_current_projection_generation(pool, &filter).await;

    // Decode cursor after filter extraction so the hash and generation can be validated.
    // Returns None (first page) or Some(KeysetAfter) for keyset continuation.
    let cursor_after: Option<db::repos::p080::KeysetAfter> = match decode_p080_cursor(
        params["cursor"].as_str(),
        &filter_hash,
        current_projection_generation,
    ) {
        Ok(after) => after,
        Err(err) => return Ok(err),
    };

    let page_size = params["page_size"].as_u64().unwrap_or(50).clamp(1, 200) as usize;
    // request_total_count: only attempt exact count when caller explicitly requests it.
    // When absent or false, return null per the approved closed request semantics.
    let request_total_count = params["request_total_count"].as_bool().unwrap_or(false);

    // Compute total_count_exact BEFORE page truncation using the budgeted counter.
    // When the exact count exceeds COUNT_BUDGET, return enumeration_budget_exceeded per the
    // proposal: "over-budget requests return error code enumeration_budget_exceeded with no
    // partial items or total_count" (proposal §5.2 / line 312).
    let total_count_exact: serde_json::Value = if request_total_count {
        match db::repos::p080::count_readback_matching_budgeted(pool, &filter).await? {
            Some(count) => serde_json::json!(count),
            None => {
                return Ok(serde_json::json!({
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
        serde_json::Value::Null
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
    // Build last_ordering_tuple from the last row on the page for the next-page cursor.
    let last_ordering_tuple: Option<serde_json::Value> = rows.last().map(|r| {
        serde_json::json!({
            "projection_updated_at": r.projection_updated_at,
            "run_id": r.run_id,
            "stage_id": r.stage_id,
            "work_item_id": r.work_item_id
        })
    });
    let (next_cursor, cursor_expires_at) = if has_next_page {
        if let Some(lot) = last_ordering_tuple {
            let (token, expires_at) = encode_p080_cursor(
                &filter_hash,
                current_projection_generation,
                include_recent_repaired,
                lot,
            );
            (
                serde_json::Value::String(token),
                serde_json::Value::String(expires_at),
            )
        } else {
            (serde_json::Value::Null, serde_json::Value::Null)
        }
    } else {
        (serde_json::Value::Null, serde_json::Value::Null)
    };

    // Proposal §6.2 (line 446): unknown fields reject with code=unknown_field.
    // Closed-schema enforcement for readback_json rows: if any DB row contains
    // a key not in the allow-list, reject with unknown_field (not schema_violation).
    for row in &rows {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&row.readback_json) {
            if let Some(obj) = parsed.as_object() {
                let unexpected: Vec<&str> = obj
                    .keys()
                    .filter(|k| !P080_READBACK_ALLOWED_KEYS.contains(&k.as_str()))
                    .map(|k| k.as_str())
                    .collect();
                if !unexpected.is_empty() {
                    // P080-MCP-REDACTION-001: do NOT reflect the raw DB key name in the
                    // error response — an adversarially written readback_json row could
                    // encode secrets or injection payloads as JSON property names.
                    // Return only the count; use a static sentinel path instead.
                    return Ok(p080_error_detail(
                        "unknown_field",
                        "readback_json contains unknown keys; closed-schema contract violated",
                        serde_json::json!({
                            "field_path": "readback_json.<redacted>",
                            "unknown_key_count": unexpected.len()
                        }),
                        None,
                    ));
                }
            }
        }
    }

    // projection_integrity reflects projection health, not row count.
    // An empty projection is valid — no stale executions currently known.
    let projection_integrity = "valid";

    let items: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            // Apply closed allow-list + string sanitization before returning
            // readback_json on any MCP/GraphQL lane.
            // On parse failure, emit a stale fallback with projection_integrity=stale
            // rather than silently emitting an empty object (proposal lines 188-189).
            let readback: serde_json::Value = serde_json::from_str(&row.readback_json)
                .map(redact_readback)
                .unwrap_or_else(|_| {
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
            serde_json::json!({
                "readback": readback,
                "last_repair_event_id": row.last_repair_event_id,
                "last_event_at": row.projection_updated_at,
                "recurrence_epoch": row.recurrence_epoch
            })
        })
        .collect();

    Ok(serde_json::json!({
        "schema_version": "p080_diagnostics_get_response_v1",
        "items": items,
        "page_info": {
            "next_cursor": next_cursor,
            "cursor_version": 1,
            "cursor_expires_at": cursor_expires_at,
            "has_next_page": has_next_page,
            "total_count_exact": total_count_exact
        },
        "projection_integrity": projection_integrity
    }))
}

async fn handle_reconcile_request(
    params: serde_json::Value,
    pool: &PgPool,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    // SEC-P080-MED-001: resource limits enforced first, before schema or auth checks.
    if let Some(err) = check_p080_resource_limits(&params, 0) {
        return Ok(err);
    }

    // schema_version is required (strict enforcement per P080 §5.1).
    if let Some(err) = check_schema_version(&params, RECONCILE_REQ_SCHEMA) {
        return Ok(err);
    }

    // requested_action must be present and from the closed vocabulary.
    // Unknown values are rejected with invalid_field (not rollout_disabled).
    let requested_action = match params["requested_action"].as_str() {
        Some(a @ ("diagnose_only" | "repair_if_safe" | "hold")) => a.to_string(),
        Some(_) => {
            return Ok(p080_error_detail(
                "invalid_field",
                "requested_action must be one of: diagnose_only, repair_if_safe, hold",
                serde_json::json!({
                    "field_path": "requested_action",
                    "reason": "value not in closed vocabulary: diagnose_only | repair_if_safe | hold"
                }),
                None,
            ));
        }
        None => {
            return Ok(p080_error_detail(
                "invalid_field",
                "requested_action is required",
                serde_json::json!({
                    "field_path": "requested_action",
                    "reason": "field is required but absent or null"
                }),
                None,
            ));
        }
    };
    let requested_action = requested_action.as_str();

    // Proposal §3.1: read_only_operator may only call diagnose_only.
    // repair_if_safe and hold require Operator class (p080:repair capability).
    if requested_action != "diagnose_only"
        && matches!(principal.class, auth::PrincipalClass::ReadOnlyOperator)
    {
        return Ok(p080_error_detail(
            "unauthorized_missing_capability",
            "read_only_operator may only request diagnose_only; repair_if_safe and hold require Operator",
            serde_json::json!({
                "required_capability": "p080:repair",
                "requested_action": requested_action
            }),
            None,
        ));
    }

    // SEC-P080-MED-001: closed-schema enforcement after action-auth but before live_disable.
    const RECONCILE_ALLOWED_FIELDS: &[&str] = &[
        "schema_version",
        "target",
        "requested_action",
        "operator_request_dedup_key",
        "operator_message",
        "expected_predicate_hash",
    ];
    if let Some(err) = check_unknown_fields(&params, RECONCILE_ALLOWED_FIELDS) {
        return Ok(err);
    }
    // SEC-P080-MED-002: validate nested 'target' object against its closed schema.
    const TARGET_ALLOWED_FIELDS: &[&str] = &["run_id", "stage_id", "work_item_id", "stale_class"];
    if let Some(err) = check_unknown_nested_fields(&params, "target", TARGET_ALLOWED_FIELDS) {
        return Ok(err);
    }

    // SEC-P080-HIGH-001 (P080-MCP-AUTHZ-001 fix): run_scope authorization must precede
    // all rollout-state checks. A scoped ReadOnlyOperator must be rejected for unauthorized
    // run_ids before they can observe live_disable or detection_only state — mirroring the
    // safe ordering in handle_diagnostics_get (lines 383-406).
    // target.run_id is a required schema field; extract it here for early auth binding.
    // If it is absent or invalid the scope check falls through to None, which fails closed
    // for restricted principals; the existing per-action field validation catches it later.
    let early_run_id = params["target"]["run_id"]
        .as_str()
        .and_then(sanitize_p080_identifier);
    if let Some(err) = check_run_scope(
        principal,
        early_run_id.as_deref(),
        "p080:diagnostics capability required; run_scope must include target.run_id",
    ) {
        return Ok(err);
    }

    // Rollout-gate checks run AFTER run-scope auth is established (P080-MCP-AUTHZ-001).
    if let Some(err) = check_live_disable(pool, "p080.reconcile.request.v1").await? {
        return Ok(err);
    }

    // SEC-P080-002: enforce server-side string length limits before any handler.
    // Schema declares these; runtime must enforce them too.
    if let Some(err) = check_max_len(&params, "operator_request_dedup_key", 128, "invalid_dedup_key")
        .or_else(|| check_max_len(&params, "operator_message", 240, "operator_message_too_large"))
    {
        return Ok(err);
    }

    // operator_request_dedup_key is forbidden for diagnose_only.
    if requested_action == "diagnose_only"
        && params["operator_request_dedup_key"].as_str().is_some()
    {
        return Ok(p080_error_detail(
            "invalid_field",
            "operator_request_dedup_key is forbidden for diagnose_only",
            serde_json::json!({
                "field_path": "operator_request_dedup_key",
                "reason": "field is not permitted when requested_action=diagnose_only"
            }),
            None,
        ));
    }

    if requested_action == "diagnose_only" {
        // diagnose_only is a
        // detection-class read of a readback row and must respect the
        // detection_only rollout gate, mirroring diagnostics.get. Default-off
        // rows seed with enabled=0, so unauthorized callers cannot infer
        // projection state until the operator promotes the class.
        if let Some(err) = check_detection_enabled(
            pool,
            "p080.reconcile.request.v1 diagnose_only requires detection_only to be enabled",
            json!({
                "requested_action": "diagnose_only",
                "rollout_disablement": "class_disabled",
            }),
        )
        .await
        {
            return Ok(err);
        }
        // DEFECT-5 fix: validate all required target fields before use.
        // unwrap_or("") on required fields is replaced with explicit rejection.
        let target = &params["target"];
        // SEC-P080-MED-001: validate length, reject control/bidi, reject oversized.
        let run_id = match require_target_field(target, "run_id", sanitize_uuid_id, "target.run_id is required and must be a valid UUID") {
            Ok(s) => s,
            Err(err) => return Ok(err),
        };
        // SEC-P080-HIGH-001: check run_scope authorization before reading target readback.
        if let Some(err) = check_run_scope(
            principal,
            Some(run_id.as_str()),
            "p080:diagnostics capability required; run_scope must include target.run_id",
        ) {
            return Ok(err);
        }
        let stage_id = match require_target_field(target, "stage_id", sanitize_p080_identifier, "target.stage_id is required, must be non-empty, <= 256 bytes, and contain no control characters") {
            Ok(s) => s,
            Err(err) => return Ok(err),
        };
        let work_item_id = match require_target_field(target, "work_item_id", sanitize_uuid_id, "target.work_item_id is required and must be a valid UUID") {
            Ok(s) => s,
            Err(err) => return Ok(err),
        };
        let stale_class_str = match target["stale_class"].as_str().filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None => {
                return Ok(p080_error_detail(
                    "invalid_field",
                    "target.stale_class is required",
                    serde_json::json!({"field_path": "target.stale_class"}),
                    None,
                ))
            }
        };

        // Validate stale_class against the closed P080StaleClass vocabulary.
        if stale_class_str
            .parse::<domain::p080::P080StaleClass>()
            .is_err()
        {
            return Ok(p080_error_detail(
                "invalid_field",
                "target.stale_class is not a recognised P080 class",
                serde_json::json!({"field_path": "target.stale_class"}),
                None,
            ));
        }
        let stale_class = stale_class_str;

        // SEC-HIGH-002 fix: route through redact_readback on every lane.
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
                let mut readback = serde_json::from_str(&row.readback_json).unwrap_or_else(|_| {
                    fallback_readback(&run_id, &stage_id, &work_item_id, &stale_class)
                });
                if readback
                    .get("running_truth")
                    .and_then(serde_json::Value::as_str)
                    == Some("stale_suspected")
                    && readback
                        .get("evidence_marker_hash")
                        .map_or(true, serde_json::Value::is_null)
                {
                    if let Ok(predicate_hash) = db::repos::p080::compute_repair_predicate_hash(
                        pool,
                        &run_id,
                        &stage_id,
                        &work_item_id,
                        &stale_class,
                    )
                    .await
                    {
                        readback["evidence_marker_hash"] =
                            serde_json::Value::String(predicate_hash);
                    }
                }
                redact_readback(readback)
            }
            _ => fallback_readback(&run_id, &stage_id, &work_item_id, &stale_class),
        };

        return Ok(serde_json::json!({
            "schema_version": "p080_reconcile_response_v1",
            "decision": "diagnosed",
            "event_id": null,
            "operator_message": "",
            "readback": readback
        }));
    }

    if requested_action == "hold" {
        // Proposal line 143 and §3.1: when hold is disabled in the current rollout
        // phase, action_disabled_in_phase wins. The proposal auth matrix (line 152)
        // requires this code — hold is a phase-gated action, not a rollout_disabled one.
        return Ok(p080_error_detail(
            "action_disabled_in_phase",
            "hold is disabled in all P080 phases pending a later proposal",
            serde_json::json!({
                "requested_action": "hold",
                "current_phase": "phase_1"
            }),
            None,
        ));
    }

    if requested_action == "repair_if_safe" {
        // Authorization check before phase check per the stable ReadOnlyOperator matrix.
        // repair_if_safe requires p080:repair capability (Operator class).
        // Since ReadOnlyOperator is now denied P080 tools at the auth layer
        // (SEC-P080-HIGH-002), this branch is only reachable by Operator principals.
        // Keep the check as defense-in-depth.
        if !matches!(principal.class, auth::PrincipalClass::Operator) {
            return Ok(p080_error_detail(
                "unauthorized_missing_capability",
                "repair_if_safe requires p080:repair capability; Operator class required",
                serde_json::json!({
                    "required_capability": "p080:repair",
                    "requested_action": "repair_if_safe"
                }),
                None,
            ));
        }

        let target = &params["target"];
        let id_msg = |field: &str| {
            format!("target.{field} is required, must be non-empty, <= 256 bytes, and contain no control characters")
        };
        let run_id = match require_target_field(target, "run_id", sanitize_p080_identifier, &id_msg("run_id")) {
            Ok(s) => s,
            Err(err) => return Ok(err),
        };
        let stage_id = match require_target_field(target, "stage_id", sanitize_p080_identifier, &id_msg("stage_id")) {
            Ok(s) => s,
            Err(err) => return Ok(err),
        };
        let work_item_id = match require_target_field(target, "work_item_id", sanitize_p080_identifier, &id_msg("work_item_id")) {
            Ok(s) => s,
            Err(err) => return Ok(err),
        };
        let stale_class = match target["stale_class"].as_str() {
            Some("acp_startup_stale") => "acp_startup_stale",
            Some("scheduler_ownership_drift") => "scheduler_ownership_drift",
            Some(_) => {
                return Ok(p080_error_detail(
                    "rollout_disabled",
                    "repair_if_safe supports acp_startup_stale and scheduler_ownership_drift; other classes remain fail-closed",
                    serde_json::json!({
                        "rollout_disablement": "class_disabled",
                        "requested_action": "repair_if_safe"
                    }),
                    None,
                ))
            }
            None => {
                return Ok(p080_error_detail(
                    "invalid_field",
                    "target.stale_class is required",
                    serde_json::json!({"field_path": "target.stale_class"}),
                    None,
                ))
            }
        };
        let dedup_key = match params["operator_request_dedup_key"]
            .as_str()
            .and_then(sanitize_p080_identifier)
        {
            Some(s) => s,
            None => {
                return Ok(p080_error_detail(
                    "invalid_dedup_key",
                    "operator_request_dedup_key is required for repair_if_safe",
                    serde_json::json!({
                        "field_path": "operator_request_dedup_key",
                        "requested_action": "repair_if_safe"
                    }),
                    None,
                ))
            }
        };

        let rollout = db::repos::p080::get_rollout_control(pool, stale_class).await;
        let rollout = match rollout {
            Ok(Some(row)) => row,
            Ok(None) | Err(_) => {
                return Ok(p080_error_detail(
                    "rollout_disabled",
                    "repair_if_safe rollout row is missing or unreadable",
                    serde_json::json!({
                        "rollout_disablement": "phase_not_reached",
                        "requested_action": "repair_if_safe"
                    }),
                    None,
                ))
            }
        };
        if !rollout.enabled {
            return Ok(p080_error_detail(
                "class_disabled",
                &format!("repair_if_safe is disabled for {stale_class}"),
                serde_json::json!({
                    "rollout_disablement": "class_disabled",
                    "requested_action": "repair_if_safe"
                }),
                None,
            ));
        }
        let phase_reached = match stale_class {
            "acp_startup_stale" => {
                matches!(
                    rollout.phase.as_str(),
                    "phase_2" | "phase_3" | "phase_4" | "phase_5"
                )
            }
            "scheduler_ownership_drift" => {
                matches!(rollout.phase.as_str(), "phase_3" | "phase_4" | "phase_5")
            }
            _ => false,
        };
        if !phase_reached {
            return Ok(p080_error_detail(
                "rollout_disabled",
                "repair_if_safe is not yet enabled (rollout phase not reached for this class)",
                serde_json::json!({
                    "rollout_disablement": "phase_not_reached",
                    "requested_action": "repair_if_safe"
                }),
                None,
            ));
        }

        let now = chrono::Utc::now();
        let now_str = now.to_rfc3339();
        let expires_at = (now + chrono::Duration::hours(24)).to_rfc3339();
        let live_disable_generation =
            match db::repos::p080::get_rollout_control(pool, "live_disable").await {
                Ok(Some(row)) => row.generation,
                _ => {
                    return Ok(p080_error_detail(
                        "live_disabled",
                        "P080 rollout-control row (live_disable) is absent; refusing to dispatch (fail-closed)",
                        serde_json::json!({
                            "rollout_disablement": "live_disabled"
                        }),
                        None,
                    ))
                }
            };
        let principal_class = principal.class.to_string();
        let request_fingerprint = compute_p080_operator_request_fingerprint(
            &run_id,
            &stage_id,
            &work_item_id,
            stale_class,
            requested_action,
            params["operator_message"].as_str(),
            params["expected_predicate_hash"].as_str(),
        );
        let repair_class_enabled_hash = compute_p080_repair_class_enabled_hash(&rollout);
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
                && entry.requested_action == requested_action
                && entry.principal_class == principal_class
                && entry.auth_policy_generation == P080_AUTH_POLICY_GENERATION
                && entry.secret_generation_id == P080_SECRET_GENERATION_ID
                && entry.rollout_phase == rollout.phase
                && entry.repair_class_enabled_hash == repair_class_enabled_hash
                && entry.live_disable_generation == live_disable_generation;
            if same_fence {
                return replay_dedup_response(&entry.response_json, "p080 dedup response_json invalid");
            }
            return Ok(p080_error_detail(
                "idempotency_conflict",
                "operator_request_dedup_key was already used for a different P080 repair request or rollout/auth fence",
                serde_json::json!({
                    "field_path": "operator_request_dedup_key",
                    "requested_action": "repair_if_safe",
                    "reason": "dedup replay fence mismatch"
                }),
                None,
            ));
        }

        let dedup_commit = db::repos::p080::P080OperatorDedupCommit {
            principal_id: principal.id.clone(),
            principal_class: principal_class.clone(),
            tool_name: "p080.reconcile.request.v1".to_string(),
            dedup_key: dedup_key.clone(),
            requested_action: requested_action.to_string(),
            rollout_phase: rollout.phase.clone(),
            auth_policy_generation: P080_AUTH_POLICY_GENERATION,
            secret_generation_id: P080_SECRET_GENERATION_ID.to_string(),
            repair_class_enabled_hash: repair_class_enabled_hash.clone(),
            live_disable_generation,
            request_fingerprint: request_fingerprint.clone(),
            now_str: now_str.clone(),
            expires_at: expires_at.clone(),
        };

        let repair_result = match stale_class {
            "acp_startup_stale" => {
                db::repos::p080::repair_acp_startup_stale_requeue_invoke_agent_checked(
                    pool,
                    &run_id,
                    &stage_id,
                    &work_item_id,
                    &principal.id,
                    params["expected_predicate_hash"].as_str(),
                    Some(&dedup_commit),
                )
                .await?
            }
            "scheduler_ownership_drift" => {
                db::repos::p080::repair_scheduler_ownership_drift_requeue_invoke_agent_checked(
                    pool,
                    &run_id,
                    &stage_id,
                    &work_item_id,
                    &principal.id,
                    params["expected_predicate_hash"].as_str(),
                    Some(&dedup_commit),
                )
                .await?
            }
            _ => unreachable!("unsupported P080 repair stale_class passed validation"),
        };

        let response = match repair_result {
            db::repos::p080::P080RepairRequeueResult::Repaired(outcome) => {
                serde_json::json!({
                    "schema_version": "p080_reconcile_response_v1",
                    "decision": "repaired",
                    "event_id": outcome.event_id,
                    "operator_message": format!("repair_if_safe accepted for {stale_class}; request fingerprint was consumed"),
                    "readback": redact_readback(outcome.readback)
                })
            }
            db::repos::p080::P080RepairRequeueResult::RaceAborted => {
                serde_json::json!({
                    "schema_version": "p080_reconcile_response_v1",
                    "decision": "race_aborted",
                    "event_id": null,
                    "operator_message": "repair_if_safe found no stale running InvokeAgent to requeue",
                    "readback": fallback_readback(&run_id, &stage_id, &work_item_id, stale_class)
                })
            }
            db::repos::p080::P080RepairRequeueResult::PredicateRevalidationFailed {
                expected,
                actual,
            } => {
                return Ok(p080_error_detail(
                    "predicate_revalidation_failed",
                    "expected_predicate_hash no longer matches the current P080 stale predicate",
                    serde_json::json!({
                        "requested_action": "repair_if_safe",
                        "field_path": "expected_predicate_hash",
                        "expected_predicate_hash": expected,
                        "actual_predicate_hash": actual
                    }),
                    None,
                ));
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
                    return replay_dedup_response(
                        &entry.response_json,
                        "p080 concurrent dedup response_json invalid",
                    );
                }
                return Ok(p080_error_detail(
                    "idempotency_conflict",
                    "operator_request_dedup_key was reserved by another P080 repair request",
                    serde_json::json!({
                        "field_path": "operator_request_dedup_key",
                        "requested_action": "repair_if_safe",
                        "reason": "dedup reservation conflict"
                    }),
                    None,
                ));
            }
        };

        return Ok(response);
    }

    // All three closed-enum actions are handled above; this is unreachable
    // due to the closed-enum validation at requested_action extraction.
    unreachable!("requested_action was validated to closed enum; all arms handled")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn replay_dedup_response(response_json: &str, err_ctx: &str) -> Result<Value> {
    let response: Value = serde_json::from_str(response_json)
        .map_err(|err| anyhow::anyhow!("{err_ctx}: {err}"))?;
    Ok(redact_reconcile_response_readback(response))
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
        ("schema_version", RECONCILE_REQ_SCHEMA),
        ("run_id", run_id),
        ("stage_id", stage_id),
        ("work_item_id", work_item_id),
        ("stale_class", stale_class),
        ("requested_action", requested_action),
        ("operator_message", operator_message.unwrap_or("")),
        ("expected_predicate_hash", expected_predicate_hash.unwrap_or("")),
    ]
    .into_iter()
    .map(|(key, value)| format!("{}:{key}:{}:{value}", key.len(), value.len()))
    .collect::<Vec<_>>()
    .join("\0");
    sha256_hex(canonical.as_bytes())
}

fn compute_p080_repair_class_enabled_hash(row: &db::repos::p080::RolloutControlRow) -> String {
    let canonical = format!(
        "class:{}\0enabled:{}\0phase:{}\0generation:{}",
        row.class, row.enabled, row.phase, row.generation
    );
    sha256_hex(canonical.as_bytes())
}

async fn handle_clear_permanent_hold(
    params: serde_json::Value,
    pool: &PgPool,
    principal: &auth::Principal,
) -> Result<serde_json::Value> {
    // SEC-P080-MED-001: resource limits enforced first, before schema or auth checks.
    if let Some(err) = check_p080_resource_limits(&params, 0) {
        return Ok(err);
    }

    // DEFECT-003 fix: validate schema_version FIRST, before any rollout gate.
    // Proposal ordering (lines 131-139): schema extraction → action auth → live_disable.
    // An invalid/missing schema_version must return unsupported_version regardless of
    // rollout state, so callers learn the version error without inferring rollout state.
    if let Some(err) = check_schema_version(&params, CLEAR_HOLD_REQ_SCHEMA) {
        return Ok(err);
    }

    // SEC-P080-MED-001: closed-schema enforcement after schema check, before live_disable.
    const HOLD_ALLOWED_FIELDS: &[&str] = &[
        "schema_version",
        "target",
        "operator_request_dedup_key",
        "operator_message",
    ];
    if let Some(err) = check_unknown_fields(&params, HOLD_ALLOWED_FIELDS) {
        return Ok(err);
    }

    if !matches!(principal.class, auth::PrincipalClass::Operator) {
        return Ok(p080_error_detail(
            "unauthorized_missing_capability",
            "clear_permanent_hold requires p080:clear_permanent_hold capability; Operator class required",
            serde_json::json!({
                "required_capability": "p080:clear_permanent_hold",
                "requested_action": "clear_permanent_hold"
            }),
            None,
        ));
    }

    // live_disable checked AFTER schema validation per proposal ordering.
    if let Some(err) = check_live_disable(pool, "p080.clear_permanent_hold.v1").await? {
        return Ok(err);
    }

    // Phase 0/1: clear_permanent_hold is only active in Phase 5.
    // Proposal §6.2 (line 312): action_disabled_in_phase requires detail.requested_action
    // and detail.current_phase.
    Ok(p080_error_detail(
        "action_disabled_in_phase",
        "p080.clear_permanent_hold.v1 is not yet enabled (requires Phase 5)",
        serde_json::json!({
            "requested_action": "clear_permanent_hold",
            "current_phase": "phase_1"
        }),
        None,
    ))
}

fn tamper_sentinel(message: &'static str) -> Value {
    json!({
        "schema_version": READBACK_SCHEMA,
        "projection_integrity": "tamper_detected",
        "operator_message": message
    })
}

/// Strip non-allow-listed keys from a parsed p080_readback_v1 object and
/// apply secret-pattern redaction to every string value.
///
/// SEC-HIGH-001 fix: all p080_readback_v1 fields are scalar types (string,
/// number, bool, null). An Object or Array value at any allowed key indicates
/// a malformed or tampered row. Such rows are replaced with a tamper-detected
/// sentinel rather than recursively preserving nested structure (which could
/// leak forbidden keys inside an allowed top-level field).
fn redact_readback(v: Value) -> Value {
    let obj = match v {
        Value::Object(m) => m,
        _ => return json!({}),
    };

    // P080-SEC-MED-002: reject rows with wrong or absent schema_version at egress.
    // Missing schema_version is treated as tamper_detected — a legitimate writer
    // always sets the exact contract value p080_readback_v1.
    if obj.get("schema_version").and_then(Value::as_str) != Some(READBACK_SCHEMA) {
        return tamper_sentinel("[tamper_detected: unrecognised or absent schema_version]");
    }

    // Reject the entire row if any allowed key holds a non-scalar value.
    for key in P080_READBACK_ALLOWED_KEYS {
        if matches!(obj.get(*key), Some(Value::Object(_) | Value::Array(_))) {
            return tamper_sentinel(
                "[tamper_detected: non-scalar value in allowed readback field]",
            );
        }
    }

    // P080-SEC-MED-002: validate repair_idempotency_key format.
    // Must be null for diagnose_only/delegated actions; otherwise must match
    // "p080-rik-" followed by exactly 24 lowercase hex characters.
    if let Some(rik) = obj.get("repair_idempotency_key") {
        if !is_valid_p080_repair_idempotency_key(rik) {
            let msg = if rik.is_string() {
                "[tamper_detected: invalid repair_idempotency_key format]"
            } else {
                "[tamper_detected: repair_idempotency_key must be a string or null]"
            };
            return tamper_sentinel(msg);
        }
    }

    // SEC-HIGH-001: fail closed for invalid closed-vocabulary enum fields at MCP egress.
    // The DB write boundary enforces these at insert time, but defence-in-depth requires
    // the egress layer to also reject rows where a field holds an out-of-vocabulary value.
    for field in [
        "stale_class",
        "running_truth",
        "hold_reason",
        "side_effect_status",
        "repair_outcome",
    ] {
        if let Some(Value::String(s)) = obj.get(field) {
            if !is_valid_readback_enum_field(field, s) {
                return tamper_sentinel(
                    "[tamper_detected: enum field outside closed vocabulary in readback payload]",
                );
            }
        }
    }

    let mut out = serde_json::Map::new();
    for key in P080_READBACK_ALLOWED_KEYS {
        if let Some(val) = obj.get(*key) {
            let sanitized = match val {
                Value::String(s) => Value::String(sanitize_readback_string(key, s)),
                other => other.clone(), // number, bool, null — pass through
            };
            out.insert((*key).to_string(), sanitized);
        }
    }
    Value::Object(out)
}

/// Maximum byte length for filter string fields.
const MAX_FILTER_STRING_BYTES: usize = 128;

/// Validate a caller-supplied UUID string (run_id, work_item_id).
/// Rejects strings that are not valid UUIDs in hyphenated form (xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx).
/// Returns the validated string (lowercased) or None if invalid.
fn sanitize_uuid_id(s: &str) -> Option<String> {
    uuid::Uuid::parse_str(s).ok().map(|u| u.to_string())
}

/// Sanitize a filter string: strip control/bidi, truncate to MAX_FILTER_STRING_BYTES.
/// Returns None if empty after stripping.
fn sanitize_filter_string(s: &str) -> Option<String> {
    let cleaned = strip_control_and_truncate(s, MAX_FILTER_STRING_BYTES);
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Compute a filter-stability hash binding a cursor to its issuing surface,
/// tool, query filter, and include_recent_repaired flag.  Including all filter
/// parameters in the hash prevents cross-preference cursor reuse where a cursor
/// issued with include_recent_repaired=true is replayed against a request with
/// include_recent_repaired=false (P080-SEC-MED-001).
fn compute_p080_filter_hash(
    filter: &db::repos::p080::ReadbackFilter,
    cursor_scope: &str,
    tool_name: &str,
    include_recent_repaired: bool,
) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for part in [
        cursor_scope,
        tool_name,
        filter.run_id.as_deref().unwrap_or(""),
        filter.stage_id.as_deref().unwrap_or(""),
        filter.work_item_id.as_deref().unwrap_or(""),
        filter.stale_class.as_deref().unwrap_or(""),
        filter.hold_reason.as_deref().unwrap_or(""),
    ] {
        h.update(part.as_bytes());
        h.update(b"\x00");
    }
    h.update(if include_recent_repaired { b"1" } else { b"0" });
    format!("{:x}", h.finalize())
}

const P080_MCP_CURSOR_SCOPE: &str = "mcp";
const P080_MCP_TOOL_NAME: &str = "p080.diagnostics.get.v1";

/// Encode a p080_cursor_v1: base64url-encoded JSON per the approved keyset contract.
///
/// Fields per the approved p080_cursor_v1 shape:
/// - cursor_version: 1
/// - cursor_scope: "mcp"
/// - tool_name: "p080.diagnostics.get.v1"
/// - filter_hash: sha256 hex binding surface + tool + filter params
/// - projection_generation: current max generation at page-issue time
/// - include_recent_repaired: matches the filter flag used for this page
/// - last_ordering_tuple: ordering key of the last row on this page
/// - expires_at: RFC3339 UTC, 1 hour from now
///
/// `offset` is intentionally absent; continuation uses the last_ordering_tuple keyset
/// bound so pages remain stable under projection rebuilds.
///
/// Returns `(cursor_token, expires_at_rfc3339)` so callers can populate the
/// `cursor_expires_at` field in `page_info` without re-decoding the token.
fn encode_p080_cursor(
    filter_hash: &str,
    projection_generation: i64,
    include_recent_repaired: bool,
    last_ordering_tuple: serde_json::Value,
) -> (String, String) {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let expires_at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let payload = serde_json::json!({
        "cursor_version": 1,
        "cursor_scope": P080_MCP_CURSOR_SCOPE,
        "tool_name": P080_MCP_TOOL_NAME,
        "filter_hash": filter_hash,
        "projection_generation": projection_generation,
        "include_recent_repaired": include_recent_repaired,
        "last_ordering_tuple": last_ordering_tuple,
        "expires_at": expires_at
    });
    let token = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
    (token, expires_at)
}

/// Decode and validate a p080_cursor_v1 issued by this MCP endpoint.
/// Returns the keyset anchor (`Some`) or None for first page (no cursor).
/// Uses the approved cursor_reason vocabulary: malformed, expired, filter_changed,
/// projection_generation_mismatch.
/// Cross-surface (cursor_scope mismatch) and wrong-tool (tool_name mismatch)
/// rejections use filter_changed per the approved P080 cursor_reason contract.
/// `current_projection_generation` is the generation fetched before pagination;
/// cursors issued at a stale generation are rejected with cursor_reason=projection_generation_mismatch.
fn cursor_err(reason: &'static str, message: &'static str) -> Value {
    p080_error_detail(
        "invalid_cursor",
        message,
        json!({ "cursor_reason": reason }),
        None,
    )
}

fn decode_p080_cursor(
    cursor: Option<&str>,
    filter_hash: &str,
    current_projection_generation: i64,
) -> Result<Option<db::repos::p080::KeysetAfter>, Value> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;

    let Some(cursor) = cursor.filter(|c| !c.is_empty()) else {
        return Ok(None);
    };
    // Base64url without padding: max reasonable payload is ~512 JSON bytes → ~684 chars.
    if cursor.len() > 2048 {
        return Err(cursor_err("malformed", "cursor exceeds maximum allowed length"));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| cursor_err("malformed", "cursor is malformed"))?;
    let json_str = std::str::from_utf8(&bytes)
        .map_err(|_| cursor_err("malformed", "cursor is malformed"))?;
    let data: Value = serde_json::from_str(json_str)
        .map_err(|_| cursor_err("malformed", "cursor is malformed"))?;
    // Validate cursor_version: must be 1 (only version currently defined).
    // A recognised-but-wrong version uses cursor_reason=version_mismatch per the
    // approved P080 cursor invalidation vocabulary; missing/unparseable uses malformed.
    match data["cursor_version"].as_i64() {
        Some(1) => {}
        Some(_) => {
            return Err(cursor_err(
                "version_mismatch",
                "cursor has an unrecognised cursor_version",
            ));
        }
        None => return Err(cursor_err("malformed", "cursor is missing cursor_version")),
    }
    // Validate cursor_scope and tool_name (cross-surface / wrong-tool use filter_changed).
    if data["cursor_scope"].as_str() != Some(P080_MCP_CURSOR_SCOPE) {
        return Err(cursor_err(
            "filter_changed",
            "cursor was not issued for this surface",
        ));
    }
    if data["tool_name"].as_str() != Some(P080_MCP_TOOL_NAME) {
        return Err(cursor_err(
            "filter_changed",
            "cursor was not issued for this tool",
        ));
    }
    // Validate projection_generation: cursor is invalidated when projection is rebuilt.
    if let Some(cursor_gen) = data["projection_generation"].as_i64() {
        if cursor_gen != current_projection_generation {
            return Err(cursor_err(
                "projection_generation_mismatch",
                "cursor was issued at a different projection_generation; re-issue the query",
            ));
        }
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
    // Extract last_ordering_tuple for keyset continuation.
    let lot = &data["last_ordering_tuple"];
    let lot_field = |key: &str, msg: &'static str| {
        lot[key]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| cursor_err("malformed", msg))
    };
    Ok(Some(db::repos::p080::KeysetAfter {
        projection_updated_at: lot_field(
            "projection_updated_at",
            "cursor last_ordering_tuple is missing projection_updated_at",
        )?,
        run_id: lot_field("run_id", "cursor last_ordering_tuple is missing run_id")?,
        stage_id: lot_field("stage_id", "cursor last_ordering_tuple is missing stage_id")?,
        work_item_id: lot_field(
            "work_item_id",
            "cursor last_ordering_tuple is missing work_item_id",
        )?,
    }))
}

/// SEC-P080-MED-003: Extract and validate filter fields from params.
///
/// If a filter field is present (non-null string) but fails validation
/// (empty, oversized, contains control/bidi chars), returns Err with an
/// `invalid_field` error response instead of silently converting to None
/// (which would broaden the query to all rows).
fn extract_filter(
    params: &serde_json::Value,
) -> Result<db::repos::p080::ReadbackFilter, serde_json::Value> {
    let f = &params["filter"];

    macro_rules! validate_id_field {
        ($field:literal) => {{
            match f[$field].as_str() {
                None => None, // absent or null → no filter on this field
                Some(s) => match sanitize_p080_identifier(s) {
                    Some(clean) => Some(clean),
                    None => {
                        return Err(p080_error_detail(
                            "invalid_field",
                            &format!("filter.{} is present but invalid (empty, oversized, or contains control characters)", $field),
                            serde_json::json!({
                                "field_path": format!("filter.{}", $field),
                                "reason": "present but failed identifier validation"
                            }),
                            None,
                        ));
                    }
                },
            }
        }};
    }

    macro_rules! validate_str_field {
        ($field:literal) => {{
            match f[$field].as_str() {
                None => None,
                Some(s) => match sanitize_filter_string(s) {
                    Some(clean) => Some(clean),
                    None => {
                        return Err(p080_error_detail(
                            "invalid_field",
                            &format!("filter.{} is present but empty after sanitization", $field),
                            serde_json::json!({
                                "field_path": format!("filter.{}", $field),
                                "reason": "present but empty after control-character stripping"
                            }),
                            None,
                        ));
                    }
                },
            }
        }};
    }

    Ok(db::repos::p080::ReadbackFilter {
        run_id: validate_id_field!("run_id"),
        stage_id: validate_id_field!("stage_id"),
        work_item_id: validate_id_field!("work_item_id"),
        stale_class: validate_str_field!("stale_class"),
        hold_reason: validate_str_field!("hold_reason"),
        include_recent_repaired: f["include_recent_repaired"].as_bool().unwrap_or(false),
    })
}

fn redact_reconcile_response_readback(mut response: serde_json::Value) -> serde_json::Value {
    if let Some(readback) = response.get_mut("readback") {
        let raw = std::mem::take(readback);
        *readback = redact_readback(raw);
    }
    response
}

fn fallback_readback(
    run_id: &str,
    stage_id: &str,
    work_item_id: &str,
    stale_class: &str,
) -> Value {
    let now = chrono::Utc::now().to_rfc3339();
    // SEC-P080-MED-001: sanitize caller-supplied strings before reflecting them.
    readback_v1_json(
        &strip_control_and_truncate(run_id, MAX_P080_IDENTIFIER_BYTES),
        &strip_control_and_truncate(stage_id, MAX_P080_IDENTIFIER_BYTES),
        &strip_control_and_truncate(work_item_id, MAX_P080_IDENTIFIER_BYTES),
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

/// Closed-schema enforcement: reject any top-level key not in `allowed`.
/// Returns a p080_error with code=unknown_field and detail.field_path/detail.reason,
/// or None if the request is schema-conformant.
fn check_unknown_fields(params: &serde_json::Value, allowed: &[&str]) -> Option<serde_json::Value> {
    if let Some(obj) = params.as_object() {
        for key in obj.keys() {
            if !allowed.contains(&key.as_str()) {
                return Some(p080_error_detail(
                    "unknown_field",
                    "request contains an unknown top-level field",
                    serde_json::json!({
                        "field_path": key,
                        "reason": "field is not defined in the p080 closed schema for this tool"
                    }),
                    None,
                ));
            }
        }
    }
    None
}

/// SEC-P080-MED-002: Closed-schema enforcement for a named nested object.
///
/// Checks a nested object at `params[field_name]` against `allowed_nested_keys`.
/// Returns a p080_error if any nested key is not in `allowed_nested_keys`, or if
/// the value is not an object (when present).
fn check_unknown_nested_fields(
    params: &serde_json::Value,
    field_name: &str,
    allowed_nested_keys: &[&str],
) -> Option<serde_json::Value> {
    let nested = &params[field_name];
    if nested.is_null() {
        return None; // absent or null — OK, field-presence enforcement is elsewhere
    }
    let obj = match nested.as_object() {
        Some(o) => o,
        None => {
            return Some(p080_error_detail(
                "invalid_field",
                &format!("field '{field_name}' must be an object"),
                serde_json::json!({
                    "field_path": field_name,
                    "reason": "expected object"
                }),
                None,
            ));
        }
    };
    for key in obj.keys() {
        if !allowed_nested_keys.contains(&key.as_str()) {
            return Some(p080_error_detail(
                "unknown_field",
                &format!("'{field_name}' contains an unknown field"),
                serde_json::json!({
                    "field_path": format!("{field_name}.{key}"),
                    "reason": "field is not defined in the p080 closed schema for this nested object"
                }),
                None,
            ));
        }
    }
    None
}

/// Map a `check_p080_run_scope` error message to the approved P080 error code.
///
/// Build a p080 error response per proposal §6.2 (L296-321).
fn p080_error_detail(
    code: &str,
    message: &str,
    detail: serde_json::Value,
    readback: Option<serde_json::Value>,
) -> serde_json::Value {
    serde_json::json!({
        "schema_version": "p080_error_response_v1",
        "code": code,
        "message": message,
        "retry_after": null,
        "readback": readback,
        "detail": detail
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use serde_json::{json, Value};

    const DIAG_SCHEMA: &str = "p080_diagnostics_get_request_v1";
    const DIAG_RESP: &str = "p080_diagnostics_get_response_v1";
    const RECON_SCHEMA: &str = "p080_reconcile_request_v1";
    const RECON_RESP: &str = "p080_reconcile_response_v1";
    const CPH_SCHEMA: &str = "p080_clear_permanent_hold_request_v1";
    const ERR_SCHEMA: &str = "p080_error_response_v1";
    const DIAG_TOOL: &str = "p080.diagnostics.get.v1";
    const RECON_TOOL: &str = "p080.reconcile.request.v1";
    const CPH_TOOL: &str = "p080.clear_permanent_hold.v1";
    const U1: &str = "00000000-0000-0000-0000-000000000001";
    const U2: &str = "00000000-0000-0000-0000-000000000002";

    async fn test_pool() -> sqlx::PgPool {
        crate::pg_fixture::registered("").await.expect("in-memory pool")
    }

    async fn seeded_pool() -> sqlx::PgPool {
        let pool = test_pool().await;
        db::repos::p080::seed_rollout_control_if_absent(&pool).await.unwrap();
        pool
    }

    async fn detect_pool() -> sqlx::PgPool {
        let pool = seeded_pool().await;
        enable_rollout_class(&pool, "detection_only").await;
        pool
    }

    fn operator() -> auth::Principal {
        auth::Principal::new("test-operator", auth::PrincipalClass::Operator)
    }

    fn ro_principal(id: &str, scope: Option<&[&str]>) -> auth::Principal {
        let mut p = auth::Principal::new(id, auth::PrincipalClass::ReadOnlyOperator);
        p.run_scope = scope.map(|s| s.iter().map(|v| (*v).to_string()).collect());
        p
    }

    async fn exec_p080(tool: &str, args: Value, pool: &sqlx::PgPool, principal: &auth::Principal) -> Value {
        execute(tool, args, pool, principal).await.unwrap()
    }

    async fn exec_diagnostics_get(pool: &sqlx::PgPool, principal: &auth::Principal) -> Value {
        exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA}), pool, principal).await
    }

    fn reconcile_args(run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str, requested_action: &str) -> Value {
        json!({
            "schema_version": RECON_SCHEMA,
            "target": { "run_id": run_id, "stage_id": stage_id, "work_item_id": work_item_id, "stale_class": stale_class },
            "requested_action": requested_action,
        })
    }

    fn repair_args(run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str, dedup_key: &str) -> Value {
        let mut v = reconcile_args(run_id, stage_id, work_item_id, stale_class, "repair_if_safe");
        v["operator_request_dedup_key"] = json!(dedup_key);
        v
    }

    fn repair_args_hash(run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str, dedup_key: &str, hash: &str) -> Value {
        let mut v = repair_args(run_id, stage_id, work_item_id, stale_class, dedup_key);
        v["expected_predicate_hash"] = json!(hash);
        v
    }

    fn cph_args(run_id: &str, stage_id: &str, work_item_id: &str, dedup_key: &str) -> Value {
        json!({
            "schema_version": CPH_SCHEMA,
            "target": { "run_id": run_id, "stage_id": stage_id, "work_item_id": work_item_id, "stale_class": "acp_startup_stale" },
            "operator_request_dedup_key": dedup_key,
        })
    }

    fn assert_err(val: &Value, code: &str) {
        assert_eq!(val["schema_version"], ERR_SCHEMA, "got {val}");
        assert_eq!(val["code"], code, "got {val}");
    }

    fn assert_err_detail(val: &Value, code: &str, detail_key: &str, detail_val: &str) {
        assert_err(val, code);
        assert_eq!(val["detail"][detail_key], detail_val, "got {val}");
    }

    async fn scalar_str(pool: &sqlx::PgPool, sql: &'static str) -> String {
        sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
    }

    async fn scalar_i64(pool: &sqlx::PgPool, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
    }

    async fn set_rollout_control_row(pool: &sqlx::PgPool, class: &str, enabled: i64, phase: &str, generation: i64, reason: &str) {
        sqlx::query(
            "WITH proposed AS MATERIALIZED (
    SELECT ($1)::text AS class, ($2)::bigint AS enabled, ($3)::text AS phase, ($4)::bigint AS generation, ('2026-01-01T00:00:00Z')::text AS updated_at, ('system')::text AS updated_by_principal_id, ($5)::text AS reason
), changed AS (
    UPDATE p080_rollout_control_v1 SET enabled=excluded.enabled, phase=excluded.phase, generation=excluded.generation, updated_at=excluded.updated_at, updated_by_principal_id=excluded.updated_by_principal_id, reason=excluded.reason
    FROM proposed excluded WHERE (p080_rollout_control_v1.class=excluded.class) RETURNING 1
), added AS (
    INSERT INTO p080_rollout_control_v1 (class,enabled,phase,generation,updated_at,updated_by_principal_id,reason)
    SELECT excluded.class,excluded.enabled,excluded.phase,excluded.generation,excluded.updated_at,excluded.updated_by_principal_id,excluded.reason FROM proposed excluded
    WHERE NOT EXISTS (SELECT 1 FROM p080_rollout_control_v1 WHERE (p080_rollout_control_v1.class=excluded.class)) RETURNING 1
)
SELECT * FROM changed UNION ALL SELECT * FROM added",
        )
        .bind(class).bind(enabled).bind(phase).bind(generation).bind(reason)
        .execute(pool).await.unwrap();
    }

    async fn enable_rollout_class_with_phase(pool: &sqlx::PgPool, class: &str, phase: &str, generation: i64) {
        set_rollout_control_row(pool, class, 1, phase, generation, "operator_change").await;
    }

    async fn enable_rollout_class(pool: &sqlx::PgPool, class: &str) {
        enable_rollout_class_with_phase(pool, class, "phase_2", 1).await;
    }

    async fn insert_readback_json(pool: &sqlx::PgPool, run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str, mut body: Value) {
        let now_str = chrono::Utc::now().to_rfc3339();
        if let Some(obj) = body.as_object_mut() {
            obj.entry("schema_version").or_insert_with(|| json!("p080_readback_v1"));
            obj.entry("run_id").or_insert_with(|| json!(run_id));
            obj.entry("stage_id").or_insert_with(|| json!(stage_id));
            obj.entry("work_item_id").or_insert_with(|| json!(work_item_id));
            obj.entry("stale_class").or_insert_with(|| json!(stale_class));
            obj.entry("running_truth").or_insert_with(|| json!("stale_suspected"));
            obj.entry("repair_action").or_insert_with(|| json!("diagnose_only"));
            obj.entry("hold_reason").or_insert_with(|| json!("rollout_disabled"));
            obj.entry("hold_age_seconds").or_insert(Value::Null);
            obj.entry("next_retry_or_backoff_time").or_insert(Value::Null);
            obj.entry("projection_updated_at").or_insert_with(|| json!(now_str));
            obj.entry("projection_integrity").or_insert_with(|| json!("valid"));
            obj.entry("executor_reregistration_state").or_insert_with(|| json!("expected"));
            obj.entry("rollout_disablement").or_insert_with(|| json!("phase_not_reached"));
            obj.entry("side_effect_status").or_insert_with(|| json!("not_applicable"));
            obj.entry("operator_message").or_insert_with(|| json!(""));
            obj.entry("evidence_marker_hash").or_insert(Value::Null);
            obj.entry("repair_idempotency_key").or_insert(Value::Null);
        }
        sqlx::query(
            "INSERT INTO p080_readback_heartbeats_v1
             (run_id, stage_id, work_item_id, stale_class, projection_generation,
              projection_updated_at, projection_integrity, readback_json, updated_at)
             VALUES ($1, $2, $3, $4, 1, $5, 'valid', $6, $5)",
        )
        .bind(run_id).bind(stage_id).bind(work_item_id).bind(stale_class)
        .bind(&now_str).bind(body.to_string())
        .execute(pool).await.unwrap();
    }

    async fn insert_stale_readback_for_class(pool: &sqlx::PgPool, run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str) {
        insert_readback_json(pool, run_id, stage_id, work_item_id, stale_class, json!({})).await;
    }

    async fn insert_stale_readback(pool: &sqlx::PgPool, run_id: &str, stage_id: &str, work_item_id: &str) {
        insert_stale_readback_for_class(pool, run_id, stage_id, work_item_id, "acp_startup_stale").await;
    }

    async fn insert_running_invoke_agent_for_repair_class(pool: &sqlx::PgPool, run_id: &str, stage_id: &str, work_item_id: &str, stale_class: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        let idea_id = format!("idea-{work_item_id}");
        let stage_exec = format!("stage-exec-{work_item_id}");
        let agent_exec = format!("agent-exec-{work_item_id}");
        sqlx::query("INSERT INTO ideas (id, title, body, status, created_at) VALUES ($1, 'P080 repair', 'body', 'draft', $2)")
            .bind(&idea_id).bind(&now).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO runs (id, idea_id, status, workflow_id, workflow_title, workspace_root, artifact_root, started_at) VALUES ($1, $2, 'running', 'wf', 'Workflow', '/tmp/ws', '/tmp/artifacts', $3)")
            .bind(run_id).bind(&idea_id).bind(&now).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO stage_executions (id, run_id, stage_id, label, status, started_at) VALUES ($1, $2, $3, 'Stage', 'running', $4)")
            .bind(&stage_exec).bind(run_id).bind(stage_id).bind(&now).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO agent_executions (id, stage_execution_id, agent_id, provider, model, status, started_at) VALUES ($1, $2, 'agent', 'codex', 'model', 'running', $3)")
            .bind(&agent_exec).bind(&stage_exec).bind(&now).execute(pool).await.unwrap();
        let payload = json!({ "stage_execution_id": stage_exec, "p058_claimed": { "agent_execution_id": agent_exec } }).to_string();
        sqlx::query("INSERT INTO work_items (id, kind, payload_json, status, run_id, stage_id, created_at, scheduled_at, started_at) VALUES ($1, 'invoke_agent', $2, 'running', $3, $4, $5, $5, $5)")
            .bind(work_item_id).bind(payload).bind(run_id).bind(stage_id).bind(&now).execute(pool).await.unwrap();
        insert_stale_readback_for_class(pool, run_id, stage_id, work_item_id, stale_class).await;
    }

    async fn insert_running_invoke_agent_for_repair(pool: &sqlx::PgPool, run_id: &str, stage_id: &str, work_item_id: &str) {
        insert_running_invoke_agent_for_repair_class(pool, run_id, stage_id, work_item_id, "acp_startup_stale").await;
    }

    fn p080_test_predicate_hash(run_id: &str, stage_id: &str, work_item_id: &str) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(format!("{run_id}:{stage_id}:{work_item_id}:acp_startup_stale"))
            .iter().map(|b| format!("{b:02x}")).collect()
    }

    fn encoded_cursor(scope: &str, tool: &str) -> String {
        let payload = json!({
            "cursor_version": 1, "cursor_scope": scope, "tool_name": tool,
            "filter_hash": "aaaa", "projection_generation": 1, "offset": 0,
            "expires_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        });
        URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes())
    }

    async fn assert_phase1_rollout_disabled_before_dedup() {
        let pool = seeded_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_1", 1).await;
        enable_rollout_class(&pool, "detection_only").await;
        insert_stale_readback(&pool, "run-fp-01", "stage-fp-01", "wi-fp-01").await;
        insert_stale_readback(&pool, "run-fp-02", "stage-fp-02", "wi-fp-02").await;
        let op = operator();
        for (r, s, w) in [("run-fp-01", "stage-fp-01", "wi-fp-01"), ("run-fp-02", "stage-fp-02", "wi-fp-02")] {
            let resp = exec_p080(RECON_TOOL, repair_args(r, s, w, "acp_startup_stale", "dedup-fp-conflict-01"), &pool, &op).await;
            assert_err(&resp, "rollout_disabled");
        }
    }

    fn build_nested_json(depth: usize) -> Value {
        let mut v = Value::Null;
        for _ in 0..depth { v = json!({ "x": v }); }
        v
    }

    #[tokio::test]
    async fn p080_missing_live_disable_row_returns_live_disabled() {
        let pool = test_pool().await;
        let op = operator();
        for (tool, args) in [
            (DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA})),
            (RECON_TOOL, reconcile_args("r", "s", "w", "acp_startup_stale", "diagnose_only")),
            (CPH_TOOL, json!({"schema_version": CPH_SCHEMA})),
        ] {
            let resp = exec_p080(tool, args, &pool, &op).await;
            assert_err_detail(&resp, "live_disabled", "rollout_disablement", "live_disabled");
        }
        assert_err(&exec_p080(CPH_TOOL, json!({}), &pool, &op).await, "unsupported_version");
    }

    #[tokio::test]
    async fn p080_deleted_live_disable_row_fails_closed() {
        let pool = seeded_pool().await;
        sqlx::query("DELETE FROM p080_rollout_control_v1 WHERE class = 'live_disable'").execute(&pool).await.unwrap();
        assert_err_detail(&exec_diagnostics_get(&pool, &operator()).await, "live_disabled", "rollout_disablement", "live_disabled");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_returns_rollout_disabled_in_phase_0() {
        let pool = seeded_pool().await;
        assert_err(&exec_diagnostics_get(&pool, &operator()).await, "rollout_disabled");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_returns_empty_page_when_detection_only_enabled() {
        let pool = detect_pool().await;
        let r = exec_diagnostics_get(&pool, &operator()).await;
        assert_eq!(r["schema_version"], DIAG_RESP);
        assert_eq!(r["items"].as_array().unwrap().len(), 0);
        assert_eq!(r["projection_integrity"], "valid");
        assert!(r["page_info"]["total_count_exact"].is_null());
    }

    #[tokio::test]
    async fn p080_diagnostics_get_total_count_honors_request_flag() {
        let pool = detect_pool().await;
        let op = operator();
        assert!(exec_diagnostics_get(&pool, &op).await["page_info"]["total_count_exact"].is_null());
        let r_false = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "request_total_count": false}), &pool, &op).await;
        assert!(r_false["page_info"]["total_count_exact"].is_null());
        let r_true = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "request_total_count": true}), &pool, &op).await;
        assert_eq!(r_true["page_info"]["total_count_exact"], 0);
    }

    #[tokio::test]
    async fn p080_diagnostics_get_is_read_only() {
        let pool = detect_pool().await;
        insert_stale_readback(&pool, "r", "s", "w").await;
        let r = exec_diagnostics_get(&pool, &operator()).await;
        assert_eq!(r["schema_version"], DIAG_RESP);
        assert_eq!(scalar_i64(&pool, "SELECT projection_generation FROM p080_readback_heartbeats_v1 WHERE run_id='r'").await, 1);
    }

    #[tokio::test]
    async fn p080_schema_version_required_returns_error() {
        let pool = seeded_pool().await;
        let op = operator();
        assert_err(&exec_p080(DIAG_TOOL, json!({}), &pool, &op).await, "unsupported_version");
        let recon_args = json!({
            "target": { "run_id": "r", "stage_id": "s", "work_item_id": "w", "stale_class": "acp_startup_stale" },
            "requested_action": "diagnose_only"
        });
        assert_err(&exec_p080(RECON_TOOL, recon_args, &pool, &op).await, "unsupported_version");
    }

    #[tokio::test]
    async fn p080_reconcile_diagnose_only_returns_diagnosed() {
        let pool = detect_pool().await;
        let r = exec_p080(RECON_TOOL, reconcile_args(U1, "stage-001", U2, "acp_startup_stale", "diagnose_only"), &pool, &operator()).await;
        assert_eq!(r["schema_version"], RECON_RESP);
        assert_eq!(r["decision"], "diagnosed");
    }

    #[tokio::test]
    async fn p080_reconcile_diagnose_only_gated_by_detection_only() {
        let pool = seeded_pool().await;
        let r = exec_p080(RECON_TOOL, reconcile_args(U1, "stage-001", U2, "acp_startup_stale", "diagnose_only"), &pool, &operator()).await;
        assert_err_detail(&r, "rollout_disabled", "rollout_disablement", "class_disabled");
    }

    #[tokio::test]
    async fn p080_reconcile_repair_if_safe_returns_rollout_disabled() {
        let pool = seeded_pool().await;
        let r = exec_p080(RECON_TOOL, repair_args("run-001", "stage-001", "wi-001", "acp_startup_stale", "dedup-key-001"), &pool, &operator()).await;
        assert_err_detail(&r, "class_disabled", "rollout_disablement", "class_disabled");
    }

    #[tokio::test]
    async fn p080_diagnose_only_rejects_dedup_key() {
        let pool = seeded_pool().await;
        let mut args = reconcile_args("run-001", "stage-001", "wi-001", "acp_startup_stale", "diagnose_only");
        args["operator_request_dedup_key"] = json!("should-be-rejected");
        assert_err(&exec_p080(RECON_TOOL, args, &pool, &operator()).await, "invalid_field");
    }

    #[tokio::test]
    async fn p080_clear_permanent_hold_returns_action_disabled() {
        let pool = seeded_pool().await;
        assert_err(&exec_p080(CPH_TOOL, cph_args("run-001", "stage-001", "wi-001", "dedup-key-001"), &pool, &operator()).await, "action_disabled_in_phase");
    }

    #[tokio::test]
    async fn p080_clear_permanent_hold_rechecks_principal_locally() {
        let pool = seeded_pool().await;
        let r = exec_p080(CPH_TOOL, cph_args("run-001", "stage-001", "wi-001", "dedup-key-001"), &pool, &ro_principal("test-readonly", None)).await;
        assert_err_detail(&r, "unauthorized_missing_capability", "required_capability", "p080:clear_permanent_hold");
    }

    #[tokio::test]
    async fn p080_diagnose_only_redacts_bearer_token_in_readback() {
        let pool = detect_pool().await;
        let (r_id, s_id, w_id) = ("00000000-0000-0000-0000-000000000003", "s-secret", "00000000-0000-0000-0000-000000000004");
        insert_readback_json(&pool, r_id, s_id, w_id, "acp_startup_stale", json!({ "operator_message": "Bearer sk-proj-abc123secrettoken9876" })).await;
        let r = exec_p080(RECON_TOOL, reconcile_args(r_id, s_id, w_id, "acp_startup_stale", "diagnose_only"), &pool, &operator()).await;
        assert_eq!(r["schema_version"], RECON_RESP);
        let msg = r["readback"]["operator_message"].as_str().unwrap_or("");
        assert_eq!(msg, "[redacted]");
        assert!(!msg.contains("sk-proj"));
    }

    #[tokio::test]
    async fn p080_diagnose_only_strips_forbidden_keys() {
        let pool = detect_pool().await;
        let (r_id, s_id, w_id) = ("00000000-0000-0000-0000-000000000005", "s-key", "00000000-0000-0000-0000-000000000006");
        insert_readback_json(&pool, r_id, s_id, w_id, "acp_startup_stale", json!({
            "_internal_token": "super-secret-value", "provider_api_key": "FORBIDDEN_KEY=shouldnotappear"
        })).await;
        let r = exec_p080(RECON_TOOL, reconcile_args(r_id, s_id, w_id, "acp_startup_stale", "diagnose_only"), &pool, &operator()).await;
        assert_eq!(r["schema_version"], RECON_RESP);
        assert!(r["readback"]["_internal_token"].is_null());
        assert!(r["readback"]["provider_api_key"].is_null());
    }

    #[tokio::test]
    async fn p080_diagnose_only_preserves_public_safe_hash_and_repair_key() {
        let pool = detect_pool().await;
        let (r_id, s_id, w_id) = ("00000000-0000-0000-0000-000000000105", "s-public-safe", "00000000-0000-0000-0000-000000000106");
        let marker = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let repair_key = "p080-rik-0123456789abcdef01234567";
        insert_readback_json(&pool, r_id, s_id, w_id, "acp_startup_stale", json!({
            "operator_message": "diagnostic hash/key should remain readable",
            "evidence_marker_hash": marker, "repair_idempotency_key": repair_key,
        })).await;
        let r = exec_p080(RECON_TOOL, reconcile_args(r_id, s_id, w_id, "acp_startup_stale", "diagnose_only"), &pool, &operator()).await;
        assert_eq!(r["schema_version"], RECON_RESP);
        assert_eq!(r["readback"]["evidence_marker_hash"], marker);
        assert_eq!(r["readback"]["repair_idempotency_key"], repair_key);
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_nested_object_in_allowed_field() {
        let pool = detect_pool().await;
        insert_readback_json(&pool, "r-tamper", "s-tamper", "w-tamper", "acp_startup_stale", json!({
            "operator_message": { "principal_id": "super-secret-id", "argv": ["/bin/sh"] }
        })).await;
        let r = exec_diagnostics_get(&pool, &operator()).await;
        assert_eq!(r["schema_version"], DIAG_RESP);
        let readback = &r["items"][0]["readback"];
        assert_eq!(readback["projection_integrity"], "tamper_detected");
        assert!(readback["operator_message"].as_object().is_none());
        let msg = readback["operator_message"].as_str().unwrap_or("");
        assert!(!msg.contains("super-secret-id") && !msg.contains("argv"));
    }

    #[tokio::test]
    async fn p080_read_only_operator_can_call_diagnose_only() {
        let pool = detect_pool().await;
        let r_id = "00000000-0000-0000-0000-000000000007";
        let r = exec_p080(RECON_TOOL, reconcile_args(r_id, "stage-ro-01", "00000000-0000-0000-0000-000000000008", "acp_startup_stale", "diagnose_only"), &pool, &ro_principal("ro-operator", Some(&[r_id]))).await;
        assert_eq!(r["schema_version"], RECON_RESP);
        assert_eq!(r["decision"], "diagnosed");
    }

    #[tokio::test]
    async fn p080_read_only_operator_rejected_for_repair_if_safe() {
        let pool = seeded_pool().await;
        let r = exec_p080(RECON_TOOL, repair_args("run-ro-02", "stage-ro-02", "wi-ro-02", "acp_startup_stale", "dedup-ro-02"), &pool, &ro_principal("ro-operator", None)).await;
        assert_err_detail(&r, "unauthorized_missing_capability", "required_capability", "p080:repair");
    }

    #[tokio::test]
    async fn p080_read_only_operator_cannot_infer_live_disable_state() {
        let pool = seeded_pool().await;
        sqlx::query("UPDATE p080_rollout_control_v1 SET enabled = 1 WHERE class = 'live_disable'").execute(&pool).await.unwrap();
        let r = exec_p080(RECON_TOOL, repair_args("run-ro-sec002", "stage-ro-sec002", "wi-ro-sec002", "acp_startup_stale", "dedup-ro-sec002"), &pool, &ro_principal("ro-operator", None)).await;
        assert_eq!(r["code"], "unauthorized_missing_capability");
        assert_ne!(r["code"], "live_disabled");
    }

    #[tokio::test]
    async fn p080_scoped_read_only_operator_diagnose_only_unauthorized_run_id_hides_live_disable() {
        let pool = seeded_pool().await;
        sqlx::query("UPDATE p080_rollout_control_v1 SET enabled = 1 WHERE class = 'live_disable'").execute(&pool).await.unwrap();
        let r = exec_p080(RECON_TOOL, reconcile_args("run-unauthorized", "stage-sec", "wi-sec", "acp_startup_stale", "diagnose_only"), &pool, &ro_principal("ro-operator-scoped", Some(&["run-authorized"]))).await;
        assert_eq!(r["code"], "unauthorized_missing_capability");
        assert_ne!(r["code"], "live_disabled");
    }

    #[tokio::test]
    async fn p080_scoped_read_only_operator_diagnose_only_unauthorized_run_id_hides_detection_state() {
        let pool = seeded_pool().await;
        let r = exec_p080(RECON_TOOL, reconcile_args("run-unauthorized", "stage-sec", "wi-sec", "warmup_pending", "diagnose_only"), &pool, &ro_principal("ro-operator-scoped2", Some(&["run-authorized"]))).await;
        assert_eq!(r["code"], "unauthorized_missing_capability");
        assert_ne!(r["code"], "rollout_disabled");
    }

    #[tokio::test]
    async fn p080_diagnose_only_missing_run_id_returns_invalid_field() {
        let pool = detect_pool().await;
        let args = json!({
            "schema_version": RECON_SCHEMA,
            "target": { "stage_id": "stage-001", "work_item_id": "wi-001", "stale_class": "acp_startup_stale" },
            "requested_action": "diagnose_only"
        });
        assert_err_detail(&exec_p080(RECON_TOOL, args, &pool, &operator()).await, "invalid_field", "field_path", "target.run_id");
    }

    #[tokio::test]
    async fn p080_diagnose_only_unknown_stale_class_returns_invalid_field() {
        let pool = detect_pool().await;
        let r = exec_p080(RECON_TOOL, reconcile_args(U1, "stage-001", U2, "not_a_valid_class", "diagnose_only"), &pool, &operator()).await;
        assert_err_detail(&r, "invalid_field", "field_path", "target.stale_class");
    }

    #[tokio::test]
    async fn p080_repair_if_safe_rollout_disabled_returns_rollout_disabled() {
        let pool = seeded_pool().await;
        let r = exec_p080(RECON_TOOL, repair_args("run-p2-01", "stage-p2-01", "wi-p2-01", "acp_startup_stale", "dedup-p2-01"), &pool, &operator()).await;
        assert_err_detail(&r, "class_disabled", "rollout_disablement", "class_disabled");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_cursor_pages_forward() {
        let pool = detect_pool().await;
        insert_stale_readback(&pool, "run-page-01", "stage-page-01", "wi-page-01").await;
        insert_stale_readback(&pool, "run-page-02", "stage-page-02", "wi-page-02").await;
        let op = operator();
        let first = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "page_size": 1}), &pool, &op).await;
        assert_eq!(first["items"].as_array().unwrap().len(), 1);
        assert_eq!(first["page_info"]["has_next_page"], true);
        let cursor = first["page_info"]["next_cursor"].as_str().expect("next cursor").to_string();
        let second = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "page_size": 1, "cursor": cursor}), &pool, &op).await;
        assert_eq!(second["items"].as_array().unwrap().len(), 1);
        assert_eq!(second["page_info"]["has_next_page"], false);
        assert_ne!(first["items"][0]["readback"]["run_id"], second["items"][0]["readback"]["run_id"]);
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_malformed_cursor() {
        let pool = detect_pool().await;
        let r = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "cursor": "not-valid-hex"}), &pool, &operator()).await;
        assert_err_detail(&r, "invalid_cursor", "cursor_reason", "malformed");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_cross_surface_cursor_with_filter_changed() {
        let pool = detect_pool().await;
        let r = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "cursor": encoded_cursor("graphql", DIAG_TOOL)}), &pool, &operator()).await;
        assert_err_detail(&r, "invalid_cursor", "cursor_reason", "filter_changed");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_wrong_tool_cursor_with_filter_changed() {
        let pool = detect_pool().await;
        let r = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "cursor": encoded_cursor("mcp", RECON_TOOL)}), &pool, &operator()).await;
        assert_err_detail(&r, "invalid_cursor", "cursor_reason", "filter_changed");
    }

    #[tokio::test]
    async fn p080_repair_if_safe_rollout_enabled_stale_returns_diagnosed() {
        let pool = detect_pool().await;
        enable_rollout_class(&pool, "acp_startup_stale").await;
        insert_stale_readback(&pool, "run-p2-02", "stage-p2-02", "wi-p2-02").await;
        let r = exec_p080(RECON_TOOL, repair_args("run-p2-02", "stage-p2-02", "wi-p2-02", "acp_startup_stale", "dedup-p2-02"), &pool, &operator()).await;
        assert_eq!(r["schema_version"], RECON_RESP);
        assert_eq!(r["decision"], "race_aborted");
    }

    #[tokio::test]
    async fn p080_repair_if_safe_phase2_requeues_acp_startup_stale() {
        let pool = detect_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_2", 2).await;
        insert_running_invoke_agent_for_repair(&pool, "run-p080-mcp-repair", "stage-p080-mcp-repair", "work-p080-mcp-repair").await;
        let r = exec_p080(RECON_TOOL, repair_args("run-p080-mcp-repair", "stage-p080-mcp-repair", "work-p080-mcp-repair", "acp_startup_stale", "dedup-p080-mcp-repair"), &pool, &operator()).await;
        assert_eq!(r["schema_version"], RECON_RESP);
        assert_eq!(r["decision"], "repaired");
        assert_eq!(r["readback"]["running_truth"], "stale_repaired");
        assert_eq!(r["readback"]["repair_action"], "acp_session_reset");
        assert_eq!(scalar_str(&pool, "SELECT status FROM work_items WHERE id = 'work-p080-mcp-repair'").await, "pending");
        assert_eq!(scalar_str(&pool, "SELECT status FROM agent_executions WHERE id = 'agent-exec-work-p080-mcp-repair'").await, "cancelled");
        assert_eq!(scalar_i64(&pool, "SELECT COUNT(*) FROM p080_operator_request_dedup_v1 WHERE operator_request_dedup_key = 'dedup-p080-mcp-repair' AND response_json LIKE '%\"decision\":\"repaired\"%'").await, 1);
    }

    #[test]
    fn p080_tool_specs_publish_closed_input_output_error_schemas() {
        let specs = tool_specs();
        let names: std::collections::HashSet<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        for spec in &specs {
            assert_eq!(spec.input_schema["additionalProperties"], false, "{}", spec.name);
            let out = spec.output_schema.as_ref().unwrap_or_else(|| panic!("{} missing output_schema", spec.name)).to_string();
            for needle in [
                "\"additionalProperties\":false", ERR_SCHEMA, "p080_readback_v1",
                "acp_startup_stale", "scheduler_ownership_drift", "helper_orphan_drift", "release_side_effect_drift",
            ] {
                assert!(out.contains(needle), "{} output_schema missing {needle}", spec.name);
            }
        }
        for expected in [DIAG_TOOL, RECON_TOOL, CPH_TOOL] {
            assert!(names.contains(expected), "missing {expected}");
        }
    }

    #[tokio::test]
    async fn p080_repair_if_safe_dedup_replay_returns_same_response() {
        let pool = detect_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_2", 2).await;
        insert_running_invoke_agent_for_repair(&pool, "run-p2-03", "stage-p2-03", "wi-p2-03").await;
        let req = repair_args("run-p2-03", "stage-p2-03", "wi-p2-03", "acp_startup_stale", "dedup-p2-03");
        let op = operator();
        let first = exec_p080(RECON_TOOL, req.clone(), &pool, &op).await;
        assert_eq!(first["schema_version"], RECON_RESP);
        assert_eq!(first["decision"], "repaired");
        assert_eq!(exec_p080(RECON_TOOL, req, &pool, &op).await, first);
        assert_eq!(scalar_i64(&pool, "SELECT COUNT(*) FROM p080_reconciliation_events_v1 WHERE run_id='run-p2-03' AND work_item_id='wi-p2-03' AND decision='repaired'").await, 1);
    }

    #[tokio::test]
    async fn p080_diagnose_only_populates_repair_predicate_hash_for_stale_row() {
        let pool = detect_pool().await;
        let (r_id, s_id, w_id) = ("00000000-0000-0000-0000-000000080201", "stage-predicate-read-01", "00000000-0000-0000-0000-000000080202");
        insert_running_invoke_agent_for_repair_class(&pool, r_id, s_id, w_id, "scheduler_ownership_drift").await;
        let r = exec_p080(RECON_TOOL, reconcile_args(r_id, s_id, w_id, "scheduler_ownership_drift", "diagnose_only"), &pool, &operator()).await;
        assert_eq!(r["decision"], "diagnosed");
        let marker = r["readback"]["evidence_marker_hash"].as_str().expect("predicate hash");
        assert!(marker.len() == 64 && marker.bytes().all(|b| b.is_ascii_hexdigit()));
        let expected = db::repos::p080::compute_repair_predicate_hash(&pool, r_id, s_id, w_id, "scheduler_ownership_drift").await.unwrap();
        assert_eq!(marker, expected);
    }

    #[tokio::test]
    async fn p080_repair_if_safe_scheduler_ownership_drift_requeues_in_phase3() {
        let pool = detect_pool().await;
        enable_rollout_class_with_phase(&pool, "scheduler_ownership_drift", "phase_3", 3).await;
        insert_running_invoke_agent_for_repair_class(&pool, "run-sched-01", "stage-sched-01", "wi-sched-01", "scheduler_ownership_drift").await;
        let hash = db::repos::p080::compute_repair_predicate_hash(&pool, "run-sched-01", "stage-sched-01", "wi-sched-01", "scheduler_ownership_drift").await.unwrap();
        let r = exec_p080(RECON_TOOL, repair_args_hash("run-sched-01", "stage-sched-01", "wi-sched-01", "scheduler_ownership_drift", "dedup-sched-01", &hash), &pool, &operator()).await;
        assert_eq!(r["schema_version"], RECON_RESP);
        assert_eq!(r["decision"], "repaired");
        assert_eq!(r["readback"]["stale_class"], "scheduler_ownership_drift");
        assert_eq!(r["readback"]["repair_action"], "scheduler_lease_reclaim");
        assert_eq!(r["readback"]["running_truth"], "stale_repaired");
        let payload: Value = serde_json::from_str(&scalar_str(&pool, "SELECT payload_json FROM work_items WHERE id = 'wi-sched-01'").await).unwrap();
        assert_eq!(payload["p080_reconciliation"]["stale_class"], "scheduler_ownership_drift");
        assert_eq!(payload["p080_reconciliation"]["reason"], "p080_scheduler_ownership_drift_repair");
        let event: (String, String, String) = sqlx::query_as("SELECT stale_class, repair_action, decision FROM p080_reconciliation_events_v1 WHERE run_id = 'run-sched-01' AND work_item_id = 'wi-sched-01'").fetch_one(&pool).await.unwrap();
        assert_eq!(event, ("scheduler_ownership_drift".into(), "scheduler_lease_reclaim".into(), "repaired".into()));
    }

    #[tokio::test]
    async fn p080_repair_if_safe_scheduler_ownership_drift_phase2_rejects_before_mutation() {
        let pool = detect_pool().await;
        enable_rollout_class_with_phase(&pool, "scheduler_ownership_drift", "phase_2", 2).await;
        insert_running_invoke_agent_for_repair_class(&pool, "run-sched-02", "stage-sched-02", "wi-sched-02", "scheduler_ownership_drift").await;
        let r = exec_p080(RECON_TOOL, repair_args("run-sched-02", "stage-sched-02", "wi-sched-02", "scheduler_ownership_drift", "dedup-sched-02"), &pool, &operator()).await;
        assert_err_detail(&r, "rollout_disabled", "rollout_disablement", "phase_not_reached");
        assert_eq!(scalar_str(&pool, "SELECT status FROM work_items WHERE id = 'wi-sched-02'").await, "running");
        assert_eq!(scalar_i64(&pool, "SELECT COUNT(*) FROM p080_operator_request_dedup_v1 WHERE operator_request_dedup_key = 'dedup-sched-02'").await, 0);
    }

    #[tokio::test]
    async fn p080_repair_if_safe_predicate_hash_changes_when_work_item_witness_changes() {
        let pool = detect_pool().await;
        enable_rollout_class_with_phase(&pool, "scheduler_ownership_drift", "phase_3", 3).await;
        insert_running_invoke_agent_for_repair_class(&pool, "run-predicate-witness-01", "stage-predicate-witness-01", "wi-predicate-witness-01", "scheduler_ownership_drift").await;
        let stale_hash = db::repos::p080::compute_repair_predicate_hash(&pool, "run-predicate-witness-01", "stage-predicate-witness-01", "wi-predicate-witness-01", "scheduler_ownership_drift").await.unwrap();
        sqlx::query("UPDATE work_items SET status = 'pending' WHERE id = 'wi-predicate-witness-01'").execute(&pool).await.unwrap();
        let r = exec_p080(RECON_TOOL, repair_args_hash("run-predicate-witness-01", "stage-predicate-witness-01", "wi-predicate-witness-01", "scheduler_ownership_drift", "dedup-predicate-witness-01", &stale_hash), &pool, &operator()).await;
        assert_err(&r, "predicate_revalidation_failed");
        assert_ne!(r["detail"]["actual_predicate_hash"], stale_hash);
        assert_eq!(scalar_i64(&pool, "SELECT COUNT(*) FROM p080_operator_request_dedup_v1 WHERE operator_request_dedup_key = 'dedup-predicate-witness-01'").await, 0);
    }

    #[tokio::test]
    async fn p080_repair_if_safe_dedup_conflict_returns_idempotency_conflict() {
        let pool = detect_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_2", 2).await;
        insert_running_invoke_agent_for_repair(&pool, "run-fp-01", "stage-fp-01", "wi-fp-01").await;
        insert_running_invoke_agent_for_repair(&pool, "run-fp-02", "stage-fp-02", "wi-fp-02").await;
        let op = operator();
        assert_eq!(exec_p080(RECON_TOOL, repair_args("run-fp-01", "stage-fp-01", "wi-fp-01", "acp_startup_stale", "dedup-fp-conflict-01"), &pool, &op).await["decision"], "repaired");
        assert_err(&exec_p080(RECON_TOOL, repair_args("run-fp-02", "stage-fp-02", "wi-fp-02", "acp_startup_stale", "dedup-fp-conflict-01"), &pool, &op).await, "idempotency_conflict");
        assert_eq!(scalar_str(&pool, "SELECT status FROM work_items WHERE id = 'wi-fp-02'").await, "running");
    }

    #[tokio::test]
    async fn p080_repair_if_safe_expected_predicate_hash_mismatch_rejects_before_mutation() {
        let pool = detect_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_2", 2).await;
        insert_running_invoke_agent_for_repair(&pool, "run-predicate-01", "stage-predicate-01", "wi-predicate-01").await;
        let wrong = p080_test_predicate_hash("run-predicate-01", "stage-predicate-01", "different-work-item");
        let r = exec_p080(RECON_TOOL, repair_args_hash("run-predicate-01", "stage-predicate-01", "wi-predicate-01", "acp_startup_stale", "dedup-predicate-mismatch-01", &wrong), &pool, &operator()).await;
        assert_err(&r, "predicate_revalidation_failed");
        assert_eq!(scalar_str(&pool, "SELECT status FROM work_items WHERE id = 'wi-predicate-01'").await, "running");
        assert_eq!(scalar_i64(&pool, "SELECT COUNT(*) FROM p080_operator_request_dedup_v1 WHERE operator_request_dedup_key = 'dedup-predicate-mismatch-01'").await, 0);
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
        let pool = test_pool().await;
        enable_rollout_class_with_phase(&pool, "acp_startup_stale", "phase_1", 1).await;
        enable_rollout_class(&pool, "detection_only").await;
        set_rollout_control_row(&pool, "live_disable", 0, "phase_0", 1, "startup_seed").await;
        insert_stale_readback(&pool, "run-ld-01", "stage-ld-01", "wi-ld-01").await;
        let req = repair_args("run-ld-01", "stage-ld-01", "wi-ld-01", "acp_startup_stale", "dedup-ld-fence-01");
        let op = operator();
        assert_eq!(exec_p080(RECON_TOOL, req.clone(), &pool, &op).await["code"], "rollout_disabled");
        sqlx::query("UPDATE p080_rollout_control_v1 SET generation=2 WHERE class='live_disable'").execute(&pool).await.unwrap();
        assert_eq!(exec_p080(RECON_TOOL, req, &pool, &op).await["code"], "rollout_disabled");
    }

    #[tokio::test]
    async fn sec_p080_med_001_read_only_operator_scoped_diagnostics_get_proceeds() {
        let pool = detect_pool().await;
        let r = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "filter": {"run_id": "run-scope-01"}}), &pool, &ro_principal("ro-test", Some(&["run-scope-01"]))).await;
        assert_eq!(r["schema_version"], DIAG_RESP);
        assert_eq!(r["items"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn sec_p080_high_001_read_only_operator_unscoped_diagnostics_get_rejected() {
        let pool = detect_pool().await;
        let p = ro_principal("ro-test", None);
        for args in [
            json!({"schema_version": DIAG_SCHEMA, "filter": {"run_id": "run-scope-01"}}),
            json!({"schema_version": DIAG_SCHEMA}),
        ] {
            assert_eq!(exec_p080(DIAG_TOOL, args, &pool, &p).await["code"], "unauthorized_missing_capability");
        }
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_unknown_top_level_field() {
        let pool = detect_pool().await;
        let r = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "unknown_key": "value"}), &pool, &operator()).await;
        assert_err_detail(&r, "unknown_field", "field_path", "unknown_key");
    }

    #[tokio::test]
    async fn p080_reconcile_request_rejects_unknown_top_level_field() {
        let pool = seeded_pool().await;
        let mut args = reconcile_args("r1", "s1", "w1", "acp_startup_stale", "diagnose_only");
        args["injected_extra"] = json!("bad");
        assert_err_detail(&exec_p080(RECON_TOOL, args, &pool, &operator()).await, "unknown_field", "field_path", "injected_extra");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_unknown_nested_filter_field() {
        let pool = detect_pool().await;
        let r = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "filter": {"run_id": "run-1", "unexpected_nested": "bad"}}), &pool, &operator()).await;
        assert_err_detail(&r, "unknown_field", "field_path", "filter.unexpected_nested");
    }

    #[tokio::test]
    async fn p080_reconcile_request_rejects_unknown_nested_target_field() {
        let pool = seeded_pool().await;
        let mut args = reconcile_args("r1", "s1", "w1", "acp_startup_stale", "diagnose_only");
        args["target"]["unexpected_nested"] = json!("bad");
        assert_err_detail(&exec_p080(RECON_TOOL, args, &pool, &operator()).await, "unknown_field", "field_path", "target.unexpected_nested");
    }

    #[tokio::test]
    async fn p080_diagnostics_get_rejects_invalid_filter_instead_of_broadening() {
        let pool = detect_pool().await;
        let r = exec_p080(DIAG_TOOL, json!({"schema_version": DIAG_SCHEMA, "filter": {"run_id": ""}}), &pool, &operator()).await;
        assert_err_detail(&r, "invalid_field", "field_path", "filter.run_id");
    }

    #[test]
    fn p080_resource_limits_use_proposal_vocabulary() {
        for (value, code) in [
            (build_nested_json(33), "json_depth_exceeded"),
            (Value::Array(vec![Value::Null; 501]), "array_length_exceeded"),
            (Value::String("x".repeat(16385)), "string_too_large"),
        ] {
            assert_eq!(check_p080_resource_limits(&value, 0).expect("must exceed")["code"], code);
        }
    }
}
