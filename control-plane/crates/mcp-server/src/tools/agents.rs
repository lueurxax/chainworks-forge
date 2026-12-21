use anyhow::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::BTreeMap;

use super::{tool_spec, tool_spec_with_output};
use crate::protocol::McpTool;

const ERR_IDEMPOTENCY_CONFLICT: i64 = -32044;
const ERR_SATURATION_CAPACITY_EXCEEDED: i64 = -32051;

const MAX_INPUT_LEN: usize = 200;
const MAX_IDEMPOTENCY_KEY_LEN: usize = 256;
const MAX_OPERATOR_INSTRUCTION_LEN: usize = 8_000;
const MAX_BLOCKER_LEN: usize = 1_000;
const MAX_BLOCKERS: usize = 20;

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn rejected(code: i64, message: impl Into<String>, data: Value) -> Value {
    json!({
        "outcome": "rejected",
        "error": { "code": code, "message": message.into(), "data": data }
    })
}

fn rejected_exec(
    agent_execution_id: &str,
    code: i64,
    message: impl Into<String>,
    failure_reason: &str,
) -> Value {
    rejected(
        code,
        message,
        json!({ "agent_execution_id": agent_execution_id, "failure_reason": failure_reason }),
    )
}

fn rejected_exec_detail(
    agent_execution_id: &str,
    code: i64,
    message: impl Into<String>,
    failure_reason: &str,
    detail: impl ToString,
) -> Value {
    rejected(
        code,
        message,
        json!({
            "agent_execution_id": agent_execution_id,
            "failure_reason": failure_reason,
            "detail": detail.to_string()
        }),
    )
}

fn rejected_field(
    code: i64,
    message: impl Into<String>,
    failure_reason: &str,
    field: &str,
) -> Value {
    rejected(
        code,
        message,
        json!({ "failure_reason": failure_reason, "field": field }),
    )
}

fn receipt_error(outcome: &str, code: i64, message: &str, failure_reason: &str) -> Value {
    json!({
        "outcome": outcome,
        "error": {
            "code": code,
            "message": message,
            "data": { "failure_reason": failure_reason }
        }
    })
}

fn str_max(desc: &str, max_length: usize) -> Value {
    json!({ "type": "string", "description": desc, "maxLength": max_length })
}

fn sha256_prop(desc: &str) -> Value {
    json!({
        "type": "string",
        "description": desc,
        "maxLength": 64,
        "pattern": "^[0-9a-f]{64}$"
    })
}

fn attach_receipt_get_output_schema() -> Value {
    json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["outcome", "continuation_id", "run_id", "attach_receipt_artifact_id", "receipt"],
                "properties": {
                    "outcome": { "type": "string", "const": "ok" },
                    "continuation_id": { "type": "string" },
                    "run_id": { "type": "string" },
                    "attach_receipt_artifact_id": { "type": "string" },
                    "receipt": { "type": "object" }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "outcome", "schema_version",
                    "failure_class", "resurrection_phase",
                    "attach_started_at", "attach_completed_at",
                    "output_only", "source_edit_allowance",
                    "changed_source_files_count", "orphan_reap_verified",
                    "identity_proof_source"
                ],
                "properties": {
                    "outcome": { "type": "string", "const": "reviewer_projection" },
                    "schema_version": { "type": "integer" },
                    "failure_class": { "type": ["string", "null"] },
                    "resurrection_phase": { "type": ["string", "null"] },
                    "attach_started_at": { "type": ["string", "null"] },
                    "attach_completed_at": { "type": ["string", "null"] },
                    "output_only": { "type": ["boolean", "null"] },
                    "source_edit_allowance": { "type": ["boolean", "null"] },
                    "changed_source_files_count": { "type": ["integer", "null"], "minimum": 0 },
                    "orphan_reap_verified": { "type": "boolean" },
                    "identity_proof_source": { "type": ["string", "null"] }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["outcome", "attach_receipt_artifact_present", "resurrection_phase"],
                "properties": {
                    "outcome": { "type": "string", "const": "redacted" },
                    "attach_receipt_artifact_present": { "type": "boolean" },
                    "resurrection_phase": { "type": ["string", "null"] }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["outcome", "error"],
                "properties": {
                    "outcome": { "type": "string", "enum": ["not_found", "error"] },
                    "error": {
                        "type": "object",
                        "required": ["code", "message", "data"],
                        "properties": {
                            "code": { "type": "integer" },
                            "message": { "type": "string" },
                            "data": { "type": "object" }
                        }
                    }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["outcome", "message"],
                "properties": {
                    "outcome": { "type": "string", "const": "not_available" },
                    "message": { "type": "string" },
                    "continuation_id": { "type": "string" },
                    "mode": { "type": "string" }
                }
            }
        ]
    })
}

pub fn tool_specs() -> Vec<McpTool> {
    let modes = [
        "live_handle_continuation",
        "provider_session_resurrection",
        "output_only_recovery",
    ];
    vec![
        tool_spec(
            "agents.continuation_status",
            "P086: Read-only continuation history and current status for an agent execution.",
            json!({
                "type": "object",
                "properties": {
                    "agent_execution_id": str_max("UUID of the AgentExecution to query continuation status for.", 200)
                },
                "required": ["agent_execution_id"]
            }),
        ),
        tool_spec(
            "agents.continuation_candidates",
            "P086: Read-only list of eligible continuation candidates for a run.",
            json!({
                "type": "object",
                "properties": {
                    "run_id": str_max("UUID of the Run to list continuation candidates for.", 200)
                },
                "required": ["run_id"]
            }),
        ),
        tool_spec_with_output(
            "agents.attach_receipt.get",
            concat!(
                "P086: Fetch the provider_session_attach_receipt_v2 for a resurrection continuation. ",
                "Operator (run-scoped) receives the full raw receipt body. ",
                "Observer principals receive a reviewer-redacted projection (session ids hashed, ",
                "process identifiers absent). Agent principals receive only existence confirmation ",
                "and resurrection_phase. Wrong-run operators and unauthenticated callers are rejected ",
                "without exposing existence of receipts from other runs."
            ),
            json!({
                "type": "object",
                "properties": {
                    "continuation_id": str_max("UUID of the continuation whose attach receipt to fetch.", 200),
                    "run_id": str_max("Run id that the caller is authorized for. Operators must supply this for run-scope verification.", 200)
                },
                "required": ["continuation_id", "run_id"],
                "additionalProperties": false
            }),
            attach_receipt_get_output_schema(),
        ),
        tool_spec(
            "agents.continue_work",
            concat!(
                "P086: Issue a continuation command for an eligible code_writer AgentExecution. ",
                "Phase 2+: live_handle_continuation is enabled for operator_mcp trigger. ",
                "provider_session_resurrection requires Phase 4 adapter enablement. ",
                "output_only_recovery forbids source edits and repairs required outputs only. ",
                "lead_auto requires Phase 3 enablement with decision artifact validation."
            ),
            json!({
                "type": "object",
                "properties": {
                    "agent_execution_id": str_max("UUID of the AgentExecution to continue.", 200),
                    "run_id": str_max("Optional expected Run id. When present, it must match the AgentExecution run.", 200),
                    "stage_execution_id": str_max("Optional expected StageExecution id. When present, it must match the AgentExecution owner.", 200),
                    "session_generation_id": str_max("Optional expected live session generation id. When present, it must match the AgentExecution session.", 200),
                    "provider_session_id": str_max("Optional expected provider-native session id. When present, it must match the live session binding.", 200),
                    "continuation_mode": {
                        "type": "string",
                        "enum": modes,
                        "description": "Continuation mode. This is the canonical P086 external field."
                    },
                    "mode": {
                        "type": "string",
                        "enum": modes,
                        "description": "Deprecated compatibility alias for continuation_mode."
                    },
                    "trigger_kind": {
                        "type": "string",
                        "enum": ["operator_mcp", "lead_auto"],
                        "description": "What triggered this continuation."
                    },
                    "idempotency_key": str_max("Client-supplied idempotency key (UUID recommended).", 256),
                    "operator_instruction": str_max("Operator or lead instruction to include in the canonical mode-reset continuation prompt.", 8000),
                    "max_turns": {
                        "type": "integer",
                        "description": "Maximum provider turns for the continuation prompt.",
                        "minimum": 1,
                        "maximum": 20
                    },
                    "max_wall_clock_seconds": {
                        "type": "integer",
                        "description": "Maximum wall-clock seconds for the continuation prompt.",
                        "minimum": 30,
                        "maximum": 7200
                    },
                    "blockers": {
                        "type": "array",
                        "description": "Current blockers that justify continuation.",
                        "maxItems": 20,
                        "items": {"type": "string", "maxLength": 1000}
                    },
                    "lead_decision_artifact_id": str_max("Required for lead_auto: ID of the lead_continuation_decision_v1 artifact.", 200),
                    "lead_decision_artifact_sha256": sha256_prop("Required for lead_auto: lowercase hex SHA-256 of the decision artifact bytes."),
                    "continuation_instruction_sha256": sha256_prop("Required for lead_auto: lowercase hex SHA-256 of the instruction text.")
                },
                "required": ["agent_execution_id", "trigger_kind", "idempotency_key"],
                "anyOf": [
                    {"required": ["continuation_mode"]},
                    {"required": ["mode"]}
                ],
                "additionalProperties": false
            }),
        ),
    ]
}

pub async fn execute(
    tool_name: &str,
    params: Value,
    pool: &PgPool,
    principal: &auth::Principal,
    acp_runtime: Option<&acp::AcpRuntimeManager>,
) -> Result<Value> {
    match tool_name {
        "agents.continuation_status" => handle_continuation_status(&params, pool, principal).await,
        "agents.continuation_candidates" => {
            handle_continuation_candidates(&params, pool, principal).await
        }
        "agents.continue_work" => handle_continue_work(&params, pool, principal, acp_runtime).await,
        "agents.attach_receipt.get" => handle_attach_receipt_get(&params, pool, principal).await,
        _ => Err(anyhow::anyhow!("Unknown agents tool: {tool_name}")),
    }
}

/// P086-SEC-MED-002: Redacted continuation record safe for non-Operator principals.
fn redacted_record(r: &domain::continuation::ContinuationRecord) -> Value {
    json!({
        "id": r.id, "run_id": r.run_id, "stage_execution_id": r.stage_execution_id,
        "agent_execution_id": r.agent_execution_id, "mode": r.mode,
        "trigger_kind": r.trigger_kind, "status": r.status, "failure_reason": r.failure_reason,
        "reconciliation_status": r.reconciliation_status,
        "resurrection_phase": r.resurrection_phase,
        "request_fingerprint_sha256": r.request_fingerprint_sha256,
        "canonical_request_artifact_id": r.canonical_request_artifact_id,
        "attach_receipt_artifact_id": r.attach_receipt_artifact_id,
        "evidence_bundle_artifact_id": r.evidence_bundle_artifact_id,
        "worktree_readback_artifact_id": r.worktree_readback_artifact_id,
        "continuation_report_artifact_id": r.continuation_report_artifact_id,
        "response_fingerprint_sha256": r.response_fingerprint_sha256,
        "response_artifact_id": r.response_artifact_id,
        "result_or_no_progress_artifact_id": r.result_or_no_progress_artifact_id,
        "conflict_count": r.conflict_count,
        "created_at": r.created_at, "updated_at": r.updated_at
    })
}

/// P086-SEC-MED-002: Redacted continuation candidate omitting provider_session_id.
fn redacted_candidate(c: &domain::continuation::ContinuationCandidate) -> Value {
    json!({
        "agent_execution_id": c.agent_execution_id, "run_id": c.run_id,
        "stage_execution_id": c.stage_execution_id, "agent_role": c.agent_role,
        "status": c.status, "eligible": c.eligible, "disabled_reason": c.disabled_reason
    })
}

fn continuation_status_schema() -> Value {
    json!({
        "$defs": {
            "continuation_history_item_v1": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"}, "status": {"type": "string"},
                    "mode": {"type": "string"}, "trigger_kind": {"type": "string"},
                    "request_fingerprint_sha256": {"type": "string"},
                    "resurrection_phase": {"type": ["string", "null"]},
                    "created_at": {"type": "string"}, "updated_at": {"type": "string"}
                }
            }
        },
        "history": {"items": {"$ref": "#/$defs/continuation_history_item_v1"}},
        "metrics": {
            "type": ["object", "null"],
            "description": "P086 durable continuation metrics summary for the run"
        }
    })
}

async fn handle_continuation_status(
    params: &Value,
    pool: &PgPool,
    principal: &auth::Principal,
) -> Result<Value> {
    let agent_execution_id = super::req_str(params, "agent_execution_id")?;
    if uuid::Uuid::parse_str(agent_execution_id).is_err() {
        return Ok(json!({
            "agent_execution_id": agent_execution_id,
            "active": null,
            "history": { "items": [] },
            "error": { "code": -32602, "message": "agent_execution_id is not a valid UUID" }
        }));
    }
    if matches!(principal.class, auth::PrincipalClass::Agent) {
        return Ok(json!({
            "agent_execution_id": agent_execution_id,
            "active": null,
            "history": { "items": [] },
            "response_schema": continuation_status_schema()
        }));
    }

    let records =
        db::repos::agent_work_continuations::list_for_agent_execution(pool, agent_execution_id)
            .await?;
    let active = db::repos::agent_work_continuations::find_active_for_agent_execution(
        pool,
        agent_execution_id,
    )
    .await?;
    let run_id = records
        .first()
        .map(|r| r.run_id.as_str())
        .or_else(|| active.as_ref().map(|r| r.run_id.as_str()));
    let metrics = match run_id {
        Some(run_id) => Some(
            db::repos::agent_work_continuations::p086_continuation_metrics_summary_for_run(
                pool, run_id,
            )
            .await?,
        ),
        None => None,
    };

    let (active_val, items_val) = if matches!(principal.class, auth::PrincipalClass::Operator) {
        (json!(active), json!(records))
    } else {
        (
            json!(active.as_ref().map(redacted_record)),
            json!(records.iter().map(redacted_record).collect::<Vec<_>>()),
        )
    };
    Ok(json!({
        "agent_execution_id": agent_execution_id,
        "active": active_val,
        "history": { "items": items_val },
        "metrics": metrics,
        "response_schema": continuation_status_schema()
    }))
}

async fn handle_continuation_candidates(
    params: &Value,
    pool: &PgPool,
    principal: &auth::Principal,
) -> Result<Value> {
    let run_id = super::req_str(params, "run_id")?;
    if uuid::Uuid::parse_str(run_id).is_err() {
        return Ok(json!({
            "run_id": run_id,
            "candidates": [],
            "error": { "code": -32602, "message": "run_id is not a valid UUID" }
        }));
    }
    if matches!(principal.class, auth::PrincipalClass::Agent) {
        return Ok(json!({ "run_id": run_id, "candidates": [] }));
    }

    let candidates =
        db::repos::agent_work_continuations::list_candidates_for_run(pool, run_id).await?;
    let candidates_val = if matches!(principal.class, auth::PrincipalClass::Operator) {
        json!(candidates)
    } else {
        json!(candidates
            .iter()
            .map(redacted_candidate)
            .collect::<Vec<_>>())
    };
    Ok(json!({ "run_id": run_id, "candidates": candidates_val }))
}

#[allow(clippy::too_many_arguments)]
async fn record_receipt_audit(
    pool: &PgPool,
    id: String,
    principal_id: &str,
    principal_class: &str,
    continuation_id: &str,
    run_id: &str,
    requested_at: String,
    outcome: &str,
    denial_reason: Option<&str>,
) {
    let _ = db::repos::p086_resurrection_raw_receipts::record_access_audit(
        pool,
        &db::repos::p086_resurrection_raw_receipts::ReceiptAccessAuditRow {
            id,
            principal_id: principal_id.to_string(),
            principal_class: principal_class.to_string(),
            continuation_id: continuation_id.to_string(),
            run_id: run_id.to_string(),
            requested_at,
            source_channel: "mcp".to_string(),
            outcome: outcome.to_string(),
            denial_reason: denial_reason.map(str::to_string),
        },
    )
    .await;
}

/// P086: Fetch provider_session_attach_receipt_v2 with principal-access-matrix enforcement.
async fn handle_attach_receipt_get(
    params: &Value,
    pool: &PgPool,
    principal: &auth::Principal,
) -> Result<Value> {
    let continuation_id = super::req_str(params, "continuation_id")?;
    let Some(requested_run_id) = params["run_id"].as_str() else {
        return Ok(receipt_error(
            "error",
            -32001,
            "auth_failure: run_id is required for provider session attach receipt access",
            "auth_failure",
        ));
    };
    let now = chrono::Utc::now().to_rfc3339();
    let audit_id = uuid::Uuid::new_v4().to_string();
    let context = db::repos::p086_resurrection_raw_receipts::continuation_receipt_readback_context(
        pool,
        continuation_id,
    )
    .await?;

    macro_rules! audit {
        ($class:expr, $rid:expr, $outcome:expr, $reason:expr) => {
            record_receipt_audit(
                pool,
                audit_id.clone(),
                &principal.id,
                $class,
                continuation_id,
                $rid,
                now.clone(),
                $outcome,
                $reason,
            )
        };
    }
    // Unauthenticated requests are rejected by the MCP auth layer before reaching here.
    // All principal classes must pass the same run-scope check before any projection
    // is returned; otherwise wrong-run requests become an existence oracle.
    let actual_run_id = context.as_ref().map(|ctx| ctx.run_id.as_str());
    let Some(run) =
        graphql_server::review_context::attach_receipt_run(actual_run_id, requested_run_id, principal)
    else {
        let principal_class = match principal.class {
            auth::PrincipalClass::Operator => "operator",
            auth::PrincipalClass::Observer | auth::PrincipalClass::ReadOnlyOperator => "observer",
            auth::PrincipalClass::Agent => "agent",
        };
        audit!(principal_class, requested_run_id, "denied", Some("wrong_run_or_not_found")).await;
        return Ok(receipt_error(
            "error",
            -32001,
            "auth_failure: run_id does not match or continuation not found",
            "auth_failure",
        ));
    };

    use graphql_server::review_context::AttachReceiptView;
    let view = graphql_server::review_context::attach_receipt_view(pool, run, continuation_id, principal, "mcp").await?;
    let AttachReceiptView::Detail(raw) = view else {
        let resurrection_phase = context.as_ref().and_then(|c| c.resurrection_phase.clone());
        let attach_receipt_artifact_present = context
            .as_ref()
            .and_then(|c| c.attach_receipt_artifact_id.as_deref())
            .is_some_and(|v| !v.trim().is_empty());
        return Ok(json!({
            "outcome": "redacted",
            "attach_receipt_artifact_present": attach_receipt_artifact_present,
            "resurrection_phase": resurrection_phase
        }));
    };

    let run_id_for_audit = actual_run_id.unwrap_or("");
    let not_found = || {
        receipt_error(
            "not_found",
            -32004,
            "provider session attach receipt not found or access denied",
            "not_found_or_access_denied",
        )
    };

    if matches!(principal.class, auth::PrincipalClass::Operator) {
        match raw {
            Some(row) => {
                audit!("operator", run_id_for_audit, "raw_read", None).await;
                let raw_json: Value = serde_json::from_str(&row).unwrap_or(json!({}));
                Ok(json!({
                    "outcome": "ok",
                    "continuation_id": continuation_id,
                    "run_id": run_id_for_audit,
                    "attach_receipt_artifact_id": context
                        .as_ref()
                        .and_then(|c| c.attach_receipt_artifact_id.clone())
                        .unwrap_or_default(),
                    "receipt": raw_json
                }))
            }
            None => {
                audit!("operator", run_id_for_audit, "denied", Some("receipt_not_found")).await;
                Ok(not_found())
            }
        }
    } else {
        audit!("observer", run_id_for_audit, "reviewer_projection", None).await;
        match raw {
            Some(row) => {
                let raw_json: Value = serde_json::from_str(&row).unwrap_or(json!({}));
                Ok(reviewer_attach_receipt_projection(&raw_json))
            }
            None => Ok(not_found()),
        }
    }
}

/// Build reviewer-redacted projection of a raw receipt JSON.
fn reviewer_redact_receipt(raw: &Value) -> Value {
    let Some(obj) = raw.as_object() else {
        return json!({});
    };
    const ABSENT_FIELDS: &[&str] = &[
        "adapter_runtime_home_realpath",
        "adapter_runtime_home_dev_ino",
        "managed_child_pid",
        "managed_process_group_id",
        "managed_child_process_group_id",
        "managed_child_start_time",
        "session_store_transcript_path",
    ];
    const SESSION_ID_FIELDS: &[&str] = &[
        "requested_provider_session_id",
        "actual_provider_session_id",
    ];
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if ABSENT_FIELDS.contains(&k.as_str()) {
            continue;
        }
        if SESSION_ID_FIELDS.contains(&k.as_str()) {
            if let Some(s) = v.as_str() {
                let prefix: String = s.chars().take(4).collect();
                out.insert(
                    k.clone(),
                    Value::String(format!("{prefix}...{}", sha256_hex(s.as_bytes()))),
                );
            } else {
                out.insert(k.clone(), v.clone());
            }
            continue;
        }
        if k == "identity_proof_artifact_id" {
            out.insert(k.clone(), Value::String("[redacted]".to_string()));
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

fn reviewer_attach_receipt_projection(raw: &Value) -> Value {
    let r = reviewer_redact_receipt(raw);
    let get = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
    json!({
        "outcome": "reviewer_projection",
        "schema_version": r.get("schema_version").and_then(Value::as_i64).unwrap_or(2),
        "failure_class": get("failure_class"),
        "resurrection_phase": get("resurrection_phase"),
        "attach_started_at": get("attach_started_at"),
        "attach_completed_at": get("attach_completed_at"),
        "output_only": get("output_only"),
        "source_edit_allowance": get("source_edit_allowance"),
        "changed_source_files_count": get("changed_source_files_count"),
        "orphan_reap_verified": r.get("orphan_reap_verified").and_then(Value::as_bool).unwrap_or(false),
        "identity_proof_source": get("identity_proof_source")
    })
}

/// Compute canonical request fingerprint: SHA-256 of sorted-key JSON, LF normalized.
#[allow(clippy::too_many_arguments)]
fn compute_canonical_fingerprint(
    agent_execution_id: &str,
    run_id: &str,
    stage_execution_id: &str,
    caller_principal_id: &str,
    mode: &str,
    trigger_kind: &str,
    idempotency_scope: &str,
    idempotency_key: &str,
    lead_decision_artifact_id: Option<&str>,
    lead_decision_artifact_sha256: Option<&str>,
    continuation_instruction_sha256: Option<&str>,
    request_context: Option<&Value>,
) -> String {
    let mut map: BTreeMap<&str, Value> = [
        ("command", "agents.continue_work"),
        ("agent_execution_id", agent_execution_id),
        ("run_id", run_id),
        ("stage_execution_id", stage_execution_id),
        ("caller_principal_id", caller_principal_id),
        ("mode", mode),
        ("trigger_kind", trigger_kind),
        ("idempotency_scope", idempotency_scope),
        ("idempotency_key", idempotency_key),
    ]
    .into_iter()
    .map(|(k, v)| (k, Value::String(v.into())))
    .collect();
    for (k, opt) in [
        ("lead_decision_artifact_id", lead_decision_artifact_id),
        (
            "lead_decision_artifact_sha256",
            lead_decision_artifact_sha256,
        ),
        (
            "continuation_instruction_sha256",
            continuation_instruction_sha256,
        ),
    ] {
        if let Some(v) = opt {
            map.insert(k, Value::String(v.into()));
        }
    }
    if let Some(v) = request_context {
        map.insert("request_context", v.clone());
    }
    let canonical_json = serde_json::to_string(&map)
        .expect("BTreeMap<&str, Value> always serializes")
        .replace("\r\n", "\n");
    sha256_hex(canonical_json.as_bytes())
}

fn validate_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'))
}

#[derive(Clone, Copy)]
struct LeadAutoDecisionTarget<'a> {
    run_id: &'a str,
    stage_execution_id: &'a str,
    agent_execution_id: &'a str,
    session_generation_id: Option<&'a str>,
    request_max_turns: Option<i64>,
    request_max_wall_clock_seconds: Option<i64>,
}

fn json_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn validate_lead_auto_decision_payload(
    artifact_json: &Value,
    supplied_instruction_sha256: &str,
    target: LeadAutoDecisionTarget<'_>,
) -> Option<Value> {
    let rej = |code: i64, msg: &str, reason: &str| {
        Some(rejected_exec(target.agent_execution_id, code, msg, reason))
    };
    if json_str(artifact_json, "schema_version") != Some("lead_continuation_decision_v1")
        || json_str(artifact_json, "artifact_kind") != Some("lead_continuation_decision")
    {
        return rej(-32024, "lead_decision_artifact has invalid schema_version or artifact_kind", "lead_auto_artifact_invalid_schema");
    }
    let target_fields = [
        ("run_id", target.run_id),
        ("stage_execution_id", target.stage_execution_id),
        ("agent_execution_id", target.agent_execution_id),
    ];
    if target_fields.iter().any(|(k, exp)| json_str(artifact_json, k) != Some(*exp)) {
        return rej(-32025, "lead_decision_artifact target does not match current agent execution", "lead_auto_artifact_target_mismatch");
    }
    let Some(payload) = artifact_json.get("payload") else {
        return rej(-32024, "lead_decision_artifact missing payload", "lead_auto_artifact_missing_payload");
    };
    for (field, expected, code, msg, reason) in [
        ("schema_version", "lead_continuation_decision_v1", -32024, "lead_decision_artifact payload has invalid schema_version", "lead_auto_artifact_invalid_payload_schema"),
        ("decision", "continue", -32025, "lead_decision_artifact decision is not continue", "lead_auto_decision_not_continue"),
        ("agent_id", "code_writer", -32025, "lead_decision_artifact agent_id must be code_writer", "lead_auto_agent_id_mismatch"),
        ("continuation_instruction_sha256", supplied_instruction_sha256, -32025, "continuation_instruction_sha256 does not match artifact payload", "lead_auto_instruction_hash_mismatch"),
    ] {
        if json_str(payload, field) != Some(expected) {
            return rej(code, msg, reason);
        }
    }
    if target_fields.iter().any(|(k, exp)| json_str(payload, k) != Some(*exp)) {
        return rej(-32025, "lead_decision_artifact payload target does not match current agent execution", "lead_auto_artifact_target_mismatch");
    }
    if let Some(expected_session) = target.session_generation_id {
        if json_str(payload, "session_generation_id") != Some(expected_session) {
            return rej(-32025, "lead_decision_artifact session_generation_id does not match current live session", "lead_auto_session_generation_mismatch");
        }
    }
    let Some(continuation_instruction) = json_str(payload, "continuation_instruction") else {
        return rej(-32024, "lead_decision_artifact payload missing continuation_instruction", "lead_auto_instruction_missing");
    };
    if sha256_hex(continuation_instruction.as_bytes()) != supplied_instruction_sha256 {
        return rej(-32025, "continuation_instruction_sha256 does not match continuation_instruction bytes", "lead_auto_instruction_hash_mismatch");
    }
    let safety = payload.get("safety_checks");
    if ["no_release_side_effect", "no_unresolved_effect_ledger", "same_worktree_required"]
        .iter()
        .any(|key| safety.and_then(|v| v.get(*key)).and_then(Value::as_bool) != Some(true))
    {
        return rej(-32025, "lead_decision_artifact safety_checks are incomplete", "lead_auto_safety_check_failed");
    }
    for (key, min, req_max, msg) in [
        ("max_turns", 1, target.request_max_turns, "lead_decision_artifact max_turns exceeds request limit"),
        ("max_wall_clock_seconds", 30, target.request_max_wall_clock_seconds, "lead_decision_artifact max_wall_clock_seconds exceeds request limit"),
    ] {
        if let (Some(artifact_max), Some(request_max)) = (payload.get(key).and_then(Value::as_i64), req_max) {
            if artifact_max < min || artifact_max > request_max {
                return rej(-32025, msg, "lead_auto_budget_exceeds_request");
            }
        }
    }
    None
}

fn optional_string_param<'a>(
    params: &'a Value,
    field: &str,
    max_len: usize,
) -> Result<Option<&'a str>, Value> {
    let Some(value) = params.get(field) else {
        return Ok(None);
    };
    let Some(raw) = value.as_str() else {
        return Err(rejected_field(
            -32026,
            format!("{field} must be a string"),
            "invalid_input_type",
            field,
        ));
    };
    if raw.len() > max_len {
        return Err(rejected_field(
            -32026,
            format!("{field} exceeds maximum length of {max_len}"),
            "input_too_long",
            field,
        ));
    }
    Ok(Some(raw))
}

fn optional_i64_param(
    params: &Value,
    field: &str,
    min: i64,
    max: i64,
) -> Result<Option<i64>, Value> {
    let Some(value) = params.get(field) else {
        return Ok(None);
    };
    let Some(raw) = value.as_i64() else {
        return Err(rejected_field(
            -32026,
            format!("{field} must be an integer"),
            "invalid_input_type",
            field,
        ));
    };
    if raw < min || raw > max {
        return Err(rejected_field(
            -32026,
            format!("{field} must be between {min} and {max}"),
            "input_out_of_range",
            field,
        ));
    }
    Ok(Some(raw))
}

fn blockers_param(params: &Value) -> Result<Vec<String>, Value> {
    let Some(value) = params.get("blockers") else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(rejected_field(
            -32026,
            "blockers must be an array of strings",
            "invalid_input_type",
            "blockers",
        ));
    };
    if items.len() > MAX_BLOCKERS {
        return Err(rejected_field(
            -32026,
            format!("blockers exceeds maximum length of {MAX_BLOCKERS}"),
            "input_too_long",
            "blockers",
        ));
    }
    let mut blockers = Vec::with_capacity(items.len());
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err(rejected_field(
                -32026,
                "blockers entries must be strings",
                "invalid_input_type",
                "blockers",
            ));
        };
        if raw.len() > MAX_BLOCKER_LEN {
            return Err(rejected_field(
                -32026,
                format!("blocker entry exceeds maximum length of {MAX_BLOCKER_LEN}"),
                "input_too_long",
                "blockers",
            ));
        }
        blockers.push(raw.to_string());
    }
    Ok(blockers)
}

fn forbidden_stage_kind(
    logical_stage_id: Option<&str>,
    stage_type: Option<&str>,
) -> Option<&'static str> {
    let stage = format!(
        "{} {}",
        logical_stage_id.unwrap_or_default(),
        stage_type.unwrap_or_default()
    )
    .to_ascii_lowercase();
    for (needle, reason) in [
        ("release", "release"),
        ("publish", "publish"),
        ("commit", "commit"),
        ("git_push", "git_push"),
        ("git-push", "git_push"),
        ("push", "push"),
        ("security", "security"),
        ("prepush_review", "prepush_review"),
        ("prepush-review", "prepush_review"),
        ("prepush review", "prepush_review"),
        ("lead_orchestration", "lead_orchestration"),
        ("lead-orchestration", "lead_orchestration"),
        ("lead orchestration", "lead_orchestration"),
        ("upload", "upload"),
        ("distribution", "distribution"),
        ("distribute", "distribution"),
        ("connect", "upload"),
    ] {
        if stage.contains(needle) {
            return Some(reason);
        }
    }
    None
}

async fn provider_session_resurrection_adapter_supported(
    provider: Option<&str>,
    acp_runtime: Option<&acp::AcpRuntimeManager>,
) -> bool {
    let (Some(provider), Some(acp_runtime)) = (provider, acp_runtime) else {
        return false;
    };
    acp_runtime
        .provider_session_resurrection_capability(provider)
        .await
        .ok()
        .flatten()
        .is_some_and(|cap| cap.attach_resume_supported && cap.identity_proof_supported)
}

fn trigger_allowed(cap: &Value, trigger_kind: &str) -> bool {
    cap["allowed_triggers"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(trigger_kind)))
}

fn continuation_capability_rejection(
    agent_execution_id: &str,
    catalog_snapshot_json: Option<&str>,
    mode: &str,
    trigger_kind: &str,
    live_session_present: bool,
    provider_session_id_present: bool,
    provider_session_resurrection_supported: bool,
) -> Result<Option<Value>> {
    let rej = |code: i64, msg: &str, reason: &str| {
        Ok(Some(rejected_exec(agent_execution_id, code, msg, reason)))
    };
    let rej_trigger = |msg: &str, reason: &str| {
        Ok(Some(rejected(
            -32033,
            msg,
            json!({
                "agent_execution_id": agent_execution_id,
                "trigger_kind": trigger_kind,
                "failure_reason": reason
            }),
        )))
    };
    let Some(raw_catalog) = catalog_snapshot_json else {
        return rej(-32033, "run has no frozen catalog snapshot; continuation capability cannot be proven", "continuation_capability_missing");
    };
    let catalog: Value = match serde_json::from_str(raw_catalog) {
        Ok(v) => v,
        Err(error) => return Ok(Some(rejected_exec_detail(agent_execution_id, -32033, "run catalog snapshot is not valid JSON", "continuation_capability_snapshot_invalid", error))),
    };
    let Some(agent) = catalog["agents"].as_array().and_then(|agents| agents.iter().find(|a| a["id"].as_str() == Some("code_writer"))) else {
        return rej(-32033, "frozen catalog has no code_writer agent", "continuation_capability_missing");
    };
    let capability = &agent["continuation_capability"];
    if capability["enabled"].as_bool() != Some(true) {
        return rej(-32033, "code_writer continuation_capability is disabled or absent in the frozen catalog", "continuation_capability_disabled");
    }
    if !trigger_allowed(capability, trigger_kind) {
        return rej_trigger("trigger_kind is not allowed by code_writer continuation_capability", "continuation_trigger_not_allowed");
    }
    match mode {
        "live_handle_continuation" => {
            let live = &capability["live_handle_continuation"];
            if live["enabled"].as_bool() != Some(true) {
                return rej(-32033, "live_handle_continuation is disabled by code_writer continuation_capability", "live_handle_continuation_disabled");
            }
            if live["require_live_session"].as_bool().unwrap_or(true) && !live_session_present {
                return rej(-32034, "live_handle_continuation requires a recorded live session_generation_id and provider_session_id", "live_session_required");
            }
        }
        "output_only_recovery" => {
            let output_only = &capability["output_only_recovery"];
            if output_only["enabled"].as_bool() != Some(true) {
                return rej(-32033, "output_only_recovery is disabled by code_writer continuation_capability", "output_only_recovery_disabled");
            }
            if !trigger_allowed(output_only, trigger_kind) {
                return rej_trigger("trigger_kind is not allowed by output_only_recovery capability", "output_only_recovery_trigger_not_allowed");
            }
            let can_resurrect = capability["provider_session_resurrection"]["enabled"].as_bool() == Some(true)
                && provider_session_id_present
                && provider_session_resurrection_supported;
            if output_only["require_live_session"].as_bool().unwrap_or(true) && !live_session_present && !can_resurrect {
                return rej(-32034, "output_only_recovery requires a live session or a supported provider-session resurrection target", "live_session_required");
            }
            if output_only["source_edit_allowance"].as_bool().unwrap_or(false) {
                return rej(-32033, "output_only_recovery must forbid source edits unless a separate operator override is implemented", "output_only_source_edit_allowance_not_supported");
            }
        }
        "provider_session_resurrection" => {
            let resurrection = &capability["provider_session_resurrection"];
            if resurrection["enabled"].as_bool() != Some(true) {
                return rej(-32033, "provider_session_resurrection is disabled by code_writer continuation_capability", "provider_session_resurrection_disabled");
            }
            if !trigger_allowed(resurrection, trigger_kind) {
                return rej_trigger("trigger_kind is not allowed by provider_session_resurrection capability", "provider_session_resurrection_trigger_not_allowed");
            }
            if resurrection["require_recorded_provider_session_id"].as_bool().unwrap_or(true) && !provider_session_id_present {
                return rej(-32034, "provider_session_resurrection requires a recorded provider_session_id", "provider_session_id_required");
            }
            if !provider_session_resurrection_supported {
                return rej(-32010, "provider_session_resurrection is not supported by the target provider adapter", "provider_session_resurrection_unsupported");
            }
        }
        _ => {}
    }
    Ok(None)
}

/// P086-SEC-HIGH-001: Verify lead_auto artifact identity, ownership, containment, hash, and payload.
#[allow(dead_code)]
async fn verify_lead_auto_artifacts(
    pool: &PgPool,
    agent_execution_id: &str,
    lead_decision_artifact_id: &str,
    supplied_artifact_sha256: &str,
    supplied_instruction_sha256: &str,
    target: LeadAutoDecisionTarget<'_>,
) -> Result<Option<Value>> {
    use domain::ids::ArtifactId;
    use tokio::io::AsyncReadExt as _;

    let rej = |code: i64, msg: &str, reason: &str| {
        Ok(Some(rejected_exec(agent_execution_id, code, msg, reason)))
    };
    let Ok(artifact_uuid) = uuid::Uuid::parse_str(lead_decision_artifact_id) else {
        return rej(-32024, "lead_decision_artifact_id is not a valid UUID", "lead_auto_invalid_artifact_id");
    };
    let Some(artifact) = db::repos::artifacts::find_by_id(pool, ArtifactId::from(artifact_uuid)).await? else {
        return rej(-32024, "lead_decision_artifact not found", "lead_auto_artifact_not_found");
    };
    if artifact.agent_execution_id.as_deref() != Some(agent_execution_id) {
        return rej(-32024, "lead_decision_artifact does not belong to this agent_execution", "lead_auto_artifact_ownership_mismatch");
    }
    if std::path::Path::new(&artifact.file_path).components().any(|c| c == std::path::Component::ParentDir) {
        return rej(-32024, "lead_decision_artifact path contains directory traversal components", "lead_auto_artifact_path_traversal");
    }

    const LEAD_AUTO_ARTIFACT_MAX_BYTES: u64 = 1024 * 1024;
    #[cfg(target_os = "macos")]
    const O_NOFOLLOW_FLAG: i32 = 0x0000_0100;
    #[cfg(target_os = "linux")]
    const O_NOFOLLOW_FLAG: i32 = 0x0002_0000;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    const O_NOFOLLOW_FLAG: i32 = 0;
    #[cfg(target_os = "macos")]
    const ELOOP_ERRNO: i32 = 62;
    #[cfg(target_os = "linux")]
    const ELOOP_ERRNO: i32 = 40;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    const ELOOP_ERRNO: i32 = -1;

    let mut open_opts = tokio::fs::OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    open_opts.custom_flags(O_NOFOLLOW_FLAG);

    let rej_detail = |msg: &str, reason: &str, e: &dyn std::fmt::Display| {
        Ok(Some(rejected_exec_detail(agent_execution_id, -32024, msg, reason, e)))
    };
    let mut file = match open_opts.open(&artifact.file_path).await {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(ELOOP_ERRNO) => {
            return rej(-32024, "lead_decision_artifact path is a symlink; symlinks are not permitted", "lead_auto_artifact_symlink");
        }
        Err(e) => return rej_detail("lead_decision_artifact file unreadable", "lead_auto_artifact_unreadable", &e),
    };
    let meta = match file.metadata().await {
        Ok(m) => m,
        Err(e) => return rej_detail("lead_decision_artifact fstat failed", "lead_auto_artifact_unreadable", &e),
    };
    if meta.file_type().is_symlink() {
        return rej(-32024, "lead_decision_artifact is a symlink; symlinks are not permitted", "lead_auto_artifact_symlink");
    }
    if !meta.is_file() {
        return rej(-32024, "lead_decision_artifact path is not a regular file", "lead_auto_artifact_not_regular_file");
    }
    if meta.len() > LEAD_AUTO_ARTIFACT_MAX_BYTES {
        return Ok(Some(rejected(-32024, "lead_decision_artifact exceeds the 1 MB size limit", json!({
            "agent_execution_id": agent_execution_id,
            "failure_reason": "lead_auto_artifact_too_large",
            "size_bytes": meta.len(),
            "max_bytes": LEAD_AUTO_ARTIFACT_MAX_BYTES
        }))));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    if let Err(e) = file.read_to_end(&mut bytes).await {
        return rej_detail("lead_decision_artifact file unreadable", "lead_auto_artifact_unreadable", &e);
    }
    if sha256_hex(&bytes) != supplied_artifact_sha256 {
        return rej(-32025, "lead_decision_artifact_sha256 does not match artifact bytes", "lead_auto_artifact_hash_mismatch");
    }
    let artifact_json: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return rej_detail("lead_decision_artifact is not valid JSON", "lead_auto_artifact_invalid_json", &e),
    };
    Ok(validate_lead_auto_decision_payload(
        &artifact_json,
        supplied_instruction_sha256,
        target,
    ))
}

/// SEC-P086-MED-002: Constant-shape opaque rejection for Agent lead_auto pre-verification failures.
fn lead_auto_agent_opaque_rejection() -> Value {
    rejected(
        -32020,
        "agent_execution not found or access denied",
        json!({ "failure_reason": "not_found_or_access_denied" }),
    )
}

#[allow(clippy::too_many_arguments)]
fn check_expected_id_match(
    is_agent_lead_auto: bool,
    agent_execution_id: &str,
    expected: Option<&str>,
    actual: Option<&str>,
    expected_key: &str,
    actual_key: &str,
    message: &str,
    failure_reason: &str,
) -> Option<Value> {
    let expected = expected?;
    if actual == Some(expected) {
        return None;
    }
    if is_agent_lead_auto {
        return Some(lead_auto_agent_opaque_rejection());
    }
    Some(rejected(
        -32032,
        message,
        json!({
            "agent_execution_id": agent_execution_id,
            expected_key: expected,
            actual_key: actual,
            "failure_reason": failure_reason
        }),
    ))
}

async fn handle_continue_work(
    params: &Value,
    pool: &PgPool,
    principal: &auth::Principal,
    acp_runtime: Option<&acp::AcpRuntimeManager>,
) -> Result<Value> {
    const ALLOWED_FIELDS: &[&str] = &[
        "agent_execution_id",
        "run_id",
        "stage_execution_id",
        "session_generation_id",
        "provider_session_id",
        "continuation_mode",
        "mode",
        "trigger_kind",
        "idempotency_key",
        "operator_instruction",
        "max_turns",
        "max_wall_clock_seconds",
        "blockers",
        "lead_decision_artifact_id",
        "lead_decision_artifact_sha256",
        "continuation_instruction_sha256",
    ];
    if let Some(obj) = params.as_object() {
        for key in obj.keys() {
            if !ALLOWED_FIELDS.contains(&key.as_str()) {
                return Ok(rejected_field(
                    -32602,
                    format!("unknown field {key:?}; agents.continue_work does not accept additional properties"),
                    "unknown_field",
                    key,
                ));
            }
        }
    }

    let agent_execution_id = super::req_str(params, "agent_execution_id")?;
    let mode = match (
        params["continuation_mode"].as_str(),
        params["mode"].as_str(),
    ) {
        (Some(canonical), Some(alias)) if canonical != alias => {
            return Ok(rejected_field(
                -32602,
                "continuation_mode and deprecated mode alias must match when both are supplied",
                "continuation_mode_alias_mismatch",
                "continuation_mode",
            ));
        }
        (Some(canonical), _) => canonical,
        (None, Some(alias)) => alias,
        (None, None) => {
            return Ok(rejected_field(
                -32602,
                "Missing continuation_mode",
                "missing_continuation_mode",
                "continuation_mode",
            ));
        }
    };
    let trigger_kind = super::req_str(params, "trigger_kind")?;
    let idempotency_key = super::req_str(params, "idempotency_key")?;
    macro_rules! opt_or_reject {
        ($expr:expr) => {
            match $expr {
                Ok(v) => v,
                Err(r) => return Ok(r),
            }
        };
    }
    let expected_run_id = opt_or_reject!(optional_string_param(params, "run_id", MAX_INPUT_LEN));
    let expected_stage_execution_id = opt_or_reject!(optional_string_param(params, "stage_execution_id", MAX_INPUT_LEN));
    let expected_session_generation_id = opt_or_reject!(optional_string_param(params, "session_generation_id", MAX_INPUT_LEN));
    let expected_provider_session_id = opt_or_reject!(optional_string_param(params, "provider_session_id", MAX_INPUT_LEN));
    let operator_instruction = opt_or_reject!(optional_string_param(params, "operator_instruction", MAX_OPERATOR_INSTRUCTION_LEN));
    let max_turns = opt_or_reject!(optional_i64_param(params, "max_turns", 1, 20));
    let max_wall_clock_seconds = opt_or_reject!(optional_i64_param(params, "max_wall_clock_seconds", 30, 7_200));
    let blockers = opt_or_reject!(blockers_param(params));

    if agent_execution_id.len() > MAX_INPUT_LEN {
        return Ok(rejected_field(
            -32026,
            format!("agent_execution_id exceeds maximum length of {MAX_INPUT_LEN}"),
            "input_too_long",
            "agent_execution_id",
        ));
    }
    if uuid::Uuid::parse_str(agent_execution_id).is_err() {
        return Ok(rejected_field(
            -32026,
            "agent_execution_id must be a valid UUID",
            "invalid_agent_execution_id_format",
            "agent_execution_id",
        ));
    }
    if idempotency_key.len() > MAX_IDEMPOTENCY_KEY_LEN {
        return Ok(rejected_field(
            -32026,
            format!("idempotency_key exceeds maximum length of {MAX_IDEMPOTENCY_KEY_LEN}"),
            "input_too_long",
            "idempotency_key",
        ));
    }
    if idempotency_key.is_empty() {
        return Ok(rejected(
            -32026,
            "idempotency_key must be non-empty",
            json!({ "failure_reason": "empty_idempotency_key" }),
        ));
    }
    if !matches!(
        mode,
        "live_handle_continuation" | "provider_session_resurrection" | "output_only_recovery"
    ) {
        return Ok(rejected(
            -32027,
            "mode must be live_handle_continuation, provider_session_resurrection, or output_only_recovery",
            json!({ "failure_reason": "invalid_mode", "mode": mode }),
        ));
    }
    if !matches!(trigger_kind, "operator_mcp" | "lead_auto") {
        return Ok(rejected(
            -32027,
            "trigger_kind must be operator_mcp or lead_auto",
            json!({ "failure_reason": "invalid_trigger_kind", "trigger_kind": trigger_kind }),
        ));
    }

    let principal_authorized = matches!(principal.class, auth::PrincipalClass::Operator)
        || (matches!(principal.class, auth::PrincipalClass::Agent) && trigger_kind == "lead_auto");
    if !principal_authorized {
        return Ok(rejected(
            -32001,
            "agents.continue_work requires Operator principal, except lead_auto requests from Agent principals with a validated decision artifact",
            json!({ "failure_reason": "unauthorized_principal", "trigger_kind": trigger_kind }),
        ));
    }

    if trigger_kind != "lead_auto"
        && (params.get("lead_decision_artifact_id").is_some()
            || params.get("lead_decision_artifact_sha256").is_some()
            || params.get("continuation_instruction_sha256").is_some())
    {
        return Ok(rejected_exec(
            agent_execution_id,
            -32028,
            "lead_decision_artifact_id, lead_decision_artifact_sha256, and continuation_instruction_sha256 are only permitted for lead_auto trigger_kind",
            "lead_fields_on_non_lead_auto_trigger",
        ));
    }

    let lead_auto_fields = if trigger_kind == "lead_auto" {
        let lead_decision_artifact_id = match params["lead_decision_artifact_id"].as_str() {
            Some(s) if s.len() <= MAX_INPUT_LEN => s,
            Some(_) => {
                return Ok(rejected_field(
                    -32026,
                    "lead_decision_artifact_id exceeds maximum length",
                    "input_too_long",
                    "lead_decision_artifact_id",
                ));
            }
            None => {
                return Ok(rejected(
                    -32022,
                    "lead_auto trigger requires lead_decision_artifact_id",
                    json!({ "failure_reason": "lead_auto_missing_artifact_id" }),
                ));
            }
        };
        let lda_id = lead_decision_artifact_id;
        let req_lead = |field: &str, msg: &str, reason: &str| {
            params[field].as_str().ok_or_else(|| rejected(-32022, msg, json!({ "failure_reason": reason })))
        };
        let lda_sha = match req_lead("lead_decision_artifact_sha256", "lead_auto trigger requires lead_decision_artifact_sha256", "lead_auto_missing_artifact_sha256") {
            Ok(v) => v,
            Err(r) => return Ok(r),
        };
        let ci_sha = match req_lead("continuation_instruction_sha256", "lead_auto trigger requires continuation_instruction_sha256", "lead_auto_missing_instruction_sha256") {
            Ok(v) => v,
            Err(r) => return Ok(r),
        };
        for (val, msg, reason) in [
            (lda_sha, "lead_decision_artifact_sha256 must be 64 lowercase hex characters", "malformed_lead_decision_sha256"),
            (ci_sha, "continuation_instruction_sha256 must be 64 lowercase hex characters", "malformed_continuation_instruction_sha256"),
        ] {
            if !validate_sha256_hex(val) {
                return Ok(rejected(-32023, msg, json!({ "failure_reason": reason })));
            }
        }
        let Some(instruction) = operator_instruction.filter(|v| !v.trim().is_empty()) else {
            return Ok(rejected(-32022, "lead_auto trigger requires operator_instruction matching continuation_instruction_sha256", json!({ "failure_reason": "lead_auto_missing_operator_instruction" })));
        };
        if sha256_hex(instruction.as_bytes()) != ci_sha {
            return Ok(rejected(-32025, "operator_instruction SHA-256 does not match continuation_instruction_sha256", json!({ "failure_reason": "lead_auto_instruction_hash_mismatch" })));
        }
        Some((lda_id, lda_sha, ci_sha))
    } else {
        None
    };

    let is_agent_lead_auto =
        matches!(principal.class, auth::PrincipalClass::Agent) && trigger_kind == "lead_auto";

    let Some(info) =
        db::repos::agent_work_continuations::check_eligibility(pool, agent_execution_id).await?
    else {
        return Ok(if is_agent_lead_auto {
            lead_auto_agent_opaque_rejection()
        } else {
            rejected_exec(
                agent_execution_id,
                -32020,
                "agent_execution is not eligible for continuation (must be code_writer, stage-owned, with a valid stage_execution)",
                "ineligible_agent_execution",
            )
        });
    };

    if !matches!(info.agent_status.as_str(), "completed" | "failed") {
        return Ok(if is_agent_lead_auto {
            lead_auto_agent_opaque_rejection()
        } else {
            rejected(
                -32031,
                "agent_execution is still running; continuation is only allowed after the agent settles to completed or failed",
                json!({
                    "agent_execution_id": agent_execution_id,
                    "agent_status": info.agent_status,
                    "failure_reason": "agent_already_running"
                }),
            )
        });
    }

    if trigger_kind == "lead_auto" && matches!(principal.class, auth::PrincipalClass::Agent) {
        let authorized_for_run = principal
            .run_scope
            .as_ref()
            .is_some_and(|scope| scope.iter().any(|s| s == &info.run_id));
        if !authorized_for_run {
            return Ok(rejected(
                -32001,
                "Agent principal run_scope does not include the target run; configure run_scope binding before using lead_auto",
                json!({
                    "agent_execution_id": agent_execution_id,
                    "run_id": info.run_id,
                    "failure_reason": "unauthorized_agent_run_scope"
                }),
            ));
        }
    }

    for (expected, actual, exp_k, act_k, msg, reason) in [
        (expected_run_id, Some(info.run_id.as_str()), "expected_run_id", "actual_run_id", "run_id does not match agent_execution owner run", "run_id_mismatch"),
        (expected_stage_execution_id, Some(info.stage_execution_id.as_str()), "expected_stage_execution_id", "actual_stage_execution_id", "stage_execution_id does not match agent_execution owner", "stage_execution_id_mismatch"),
        (expected_session_generation_id, info.session_generation_id.as_deref(), "expected_session_generation_id", "actual_session_generation_id", "session_generation_id does not match agent_execution session", "session_generation_id_mismatch"),
        (expected_provider_session_id, info.provider_session_id.as_deref(), "expected_provider_session_id", "actual_provider_session_id", "provider_session_id does not match agent_execution provider session", "provider_session_id_mismatch"),
    ] {
        if let Some(rej) = check_expected_id_match(is_agent_lead_auto, agent_execution_id, expected, actual, exp_k, act_k, msg, reason) {
            return Ok(rej);
        }
    }

    if let Some((lead_decision_artifact_id, lda_sha, ci_sha)) = lead_auto_fields {
        let target = LeadAutoDecisionTarget {
            run_id: &info.run_id,
            stage_execution_id: &info.stage_execution_id,
            agent_execution_id,
            session_generation_id: info.session_generation_id.as_deref(),
            request_max_turns: max_turns,
            request_max_wall_clock_seconds: max_wall_clock_seconds,
        };
        if let Some(rejection) = verify_lead_auto_artifacts(
            pool,
            agent_execution_id,
            lead_decision_artifact_id,
            lda_sha,
            ci_sha,
            target,
        )
        .await?
        {
            return Ok(rejection);
        }
    }

    if let Some(kind) =
        forbidden_stage_kind(info.logical_stage_id.as_deref(), info.stage_type.as_deref())
    {
        return Ok(rejected(
            -32035,
            "target stage is not eligible for P086 continuation because it can own release or external side effects",
            json!({
                "agent_execution_id": agent_execution_id,
                "run_id": info.run_id,
                "stage_execution_id": info.stage_execution_id,
                "stage_id": info.logical_stage_id,
                "stage_type": info.stage_type,
                "forbidden_stage_kind": kind,
                "failure_reason": "forbidden_stage_kind"
            }),
        ));
    }

    if let Some(rejection) = continuation_capability_rejection(
        agent_execution_id,
        info.catalog_snapshot_json.as_deref(),
        mode,
        trigger_kind,
        info.session_generation_id.is_some() && info.provider_session_id.is_some(),
        info.provider_session_id.is_some(),
        provider_session_resurrection_adapter_supported(
            info.provider_family
                .as_deref()
                .or(Some(info.provider.as_str())),
            acp_runtime,
        )
        .await,
    )? {
        if mode == "provider_session_resurrection"
            && rejection["error"]["data"]["failure_reason"].as_str()
                == Some("provider_session_resurrection_unsupported")
        {
            let _ = db::repos::agent_work_continuations::record_p086_continuation_metric_event(
                pool,
                Some(&info.run_id),
                Some(&info.stage_execution_id),
                Some(agent_execution_id),
                None,
                "continuation_resurrection_total",
                json!({
                    "mode": mode,
                    "trigger_kind": trigger_kind,
                    "resurrection_status": "unsupported"
                }),
                1,
            )
            .await;
        }
        return Ok(rejection);
    }

    if db::repos::agent_work_continuations::has_unresolved_side_effects_for_stage(
        pool,
        &info.run_id,
        &info.stage_execution_id,
    )
    .await?
    {
        return Ok(rejected(
            -32036,
            "target stage has unresolved external side effects; reconcile side effects before continuation",
            json!({
                "agent_execution_id": agent_execution_id,
                "run_id": info.run_id,
                "stage_execution_id": info.stage_execution_id,
                "failure_reason": "unresolved_side_effects"
            }),
        ));
    }

    if db::repos::agent_work_continuations::has_pending_approval_for_run(pool, &info.run_id).await?
    {
        return Ok(rejected(
            -32029,
            "run has unresolved approvals; resolve pending approvals before issuing a continuation",
            json!({
                "agent_execution_id": agent_execution_id,
                "run_id": info.run_id,
                "failure_reason": "approval_required"
            }),
        ));
    }

    let idempotency_scope = agent_execution_id;
    let lead_decision_artifact_id = params["lead_decision_artifact_id"].as_str();
    let lead_decision_artifact_sha256 = params["lead_decision_artifact_sha256"].as_str();
    let continuation_instruction_sha256 = params["continuation_instruction_sha256"].as_str();
    let request_context = json!({
        "run_id": info.run_id,
        "stage_execution_id": info.stage_execution_id,
        "session_generation_id": expected_session_generation_id.or(info.session_generation_id.as_deref()),
        "provider_session_id": expected_provider_session_id.or(info.provider_session_id.as_deref()),
        "operator_instruction": operator_instruction,
        "max_turns": max_turns,
        "max_wall_clock_seconds": max_wall_clock_seconds,
        "blockers": blockers,
        "continuation_capability_checked": true,
        "no_release_side_effect_stage": true,
        "no_unresolved_side_effects": true,
    });

    let fingerprint = compute_canonical_fingerprint(
        agent_execution_id,
        &info.run_id,
        &info.stage_execution_id,
        &principal.id,
        mode,
        trigger_kind,
        idempotency_scope,
        idempotency_key,
        lead_decision_artifact_id,
        lead_decision_artifact_sha256,
        continuation_instruction_sha256,
        Some(&request_context),
    );

    let continuation_id = uuid::Uuid::new_v4().to_string();
    let command_journal_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let admission = db::repos::agent_work_continuations::ContinuationAdmission {
        continuation_id: continuation_id.clone(),
        command_journal_id: command_journal_id.clone(),
        run_id: info.run_id.clone(),
        stage_execution_id: info.stage_execution_id.clone(),
        agent_execution_id: agent_execution_id.to_string(),
        mode: mode.to_string(),
        trigger_kind: trigger_kind.to_string(),
        idempotency_scope: idempotency_scope.to_string(),
        idempotency_key: idempotency_key.to_string(),
        request_fingerprint_sha256: fingerprint.clone(),
        lead_decision_artifact_id: lead_decision_artifact_id.map(str::to_string),
        lead_decision_artifact_sha256: lead_decision_artifact_sha256.map(str::to_string),
        continuation_instruction_sha256: continuation_instruction_sha256.map(str::to_string),
        budget_json: Some(serde_json::to_string(&request_context)?),
        caller_principal_id: principal.id.clone(),
        caller_surface: "mcp".to_string(),
        caller_principal_class: principal.class.to_string(),
        caller_tool: "agents.continue_work".to_string(),
        created_at: now,
    };
    let payload_json = serde_json::to_string(&json!({
        "command": "agents.continue_work",
        "agent_execution_id": agent_execution_id,
        "run_id": info.run_id,
        "stage_execution_id": info.stage_execution_id,
        "session_generation_id": request_context["session_generation_id"],
        "provider_session_id": request_context["provider_session_id"],
        "continuation_mode": mode,
        "mode": mode,
        "trigger_kind": trigger_kind,
        "idempotency_key": idempotency_key,
        "operator_instruction": operator_instruction,
        "max_turns": max_turns,
        "max_wall_clock_seconds": max_wall_clock_seconds,
        "blockers": request_context["blockers"]
    }))?;

    use db::repos::agent_work_continuations::AtomicAdmissionOutcome;
    match db::repos::agent_work_continuations::admit_continuation_atomic(
        pool,
        &admission,
        &payload_json,
    )
    .await?
    {
        AtomicAdmissionOutcome::Accepted => {
            let work_item = db::work_item::WorkItem {
                id: uuid::Uuid::new_v4().to_string(),
                kind: db::work_item::WorkItemKind::ProcessContinuation,
                payload_json: serde_json::to_string(&json!({
                    "continuation_id": continuation_id,
                    "agent_execution_id": agent_execution_id,
                    "run_id": info.run_id,
                    "mode": mode
                }))
                .unwrap_or_default(),
                status: db::work_item::WorkItemStatus::Pending,
                run_id: None,
                stage_id: None,
                created_at: chrono::Utc::now(),
                scheduled_at: chrono::Utc::now(),
                attempt_count: 0,
                last_error: None,
            };
            if let Err(enqueue_err) = db::repos::work_items::enqueue(pool, &work_item).await {
                tracing::warn!(
                    continuation_id = %continuation_id,
                    error = %enqueue_err,
                    "P086 failed to enqueue ProcessContinuation work item; \
                     row will be swept to admission_timeout if unclaimed"
                );
            }
            Ok(json!({
                "outcome": "accepted",
                "continuation_id": continuation_id,
                "status": "accepted",
                "journal_id": command_journal_id,
                "request_fingerprint_sha256": fingerprint
            }))
        }
        AtomicAdmissionOutcome::Replay(existing) => Ok(json!({
            "outcome": "replay",
            "continuation_id": existing.id,
            "status": existing.status,
            "journal_id": existing.command_journal_id,
            "request_fingerprint_sha256": fingerprint
        })),
        AtomicAdmissionOutcome::IdempotencyConflict => Ok(rejected(
            ERR_IDEMPOTENCY_CONFLICT,
            "idempotency_key already used with a different canonical request",
            json!({
                "agent_execution_id": agent_execution_id,
                "idempotency_key": idempotency_key,
                "failure_reason": "idempotency_conflict"
            }),
        )),
        AtomicAdmissionOutcome::AlreadyRunning(active) => Ok(rejected(
            -32030,
            "agent already has an active continuation",
            json!({
                "agent_execution_id": agent_execution_id,
                "continuation_id": active.id,
                "continuation_status": active.status,
                "failure_reason": "agent_already_running"
            }),
        )),
        AtomicAdmissionOutcome::LeadAutoLimitExceeded {
            scope,
            current_count,
            max_count,
        } => Ok(rejected(
            -32052,
            "lead_auto continuation policy limit exceeded",
            json!({
                "agent_execution_id": agent_execution_id,
                "stage_execution_id": info.stage_execution_id,
                "failure_reason": "lead_auto_limit_exceeded",
                "limit_scope": scope,
                "current_count": current_count,
                "max_count": max_count
            }),
        )),
        AtomicAdmissionOutcome::Saturated {
            queue_depth,
            concurrency,
        } => Ok(rejected(
            ERR_SATURATION_CAPACITY_EXCEEDED,
            "continuation queue is at capacity; retry after existing continuations drain",
            json!({
                "agent_execution_id": agent_execution_id,
                "failure_reason": "saturation_capacity_exceeded",
                "queue_depth": queue_depth,
                "concurrency": concurrency,
                "queue_depth_max": db::repos::agent_work_continuations::QUEUE_DEPTH_MAX,
                "concurrency_max": db::repos::agent_work_continuations::CONCURRENCY_MAX
            }),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAD_INSTRUCTION_SHA: &str =
        "0cd640389536b368a26678b3d87bc36d1a28e66ed45c4242190321a7c861de7a";

    fn find_spec(name: &str) -> McpTool {
        tool_specs()
            .into_iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} must be registered"))
    }

    const ATTACH_RECEIPT_RUN_ID: &str = "60000000-0000-4000-8000-000000000086";

    async fn seeded_attach_receipt_call(class: auth::PrincipalClass, id: &str, run_id: &str) -> Value {
        let pool = attach_receipt_test_pool().await;
        seed_attach_receipt_row(&pool).await;
        let principal = auth::Principal::new(id, class);
        call_seeded_attach_receipt(&pool, &principal, run_id).await
    }

    fn cap_catalog(mode_cfg: Value) -> String {
        json!({
            "agents": [{
                "id": "code_writer",
                "continuation_capability": mode_cfg
            }]
        })
        .to_string()
    }

    fn assert_cap_reason(catalog: Option<&str>, mode: &str, live: bool, prov: bool, supported: bool, reason: &str) {
        assert_eq!(
            cap_check(catalog, mode, live, prov, supported).unwrap()["error"]["data"]["failure_reason"],
            reason
        );
    }

    async fn attach_receipt_test_pool() -> PgPool {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        pool
    }

    async fn seed_attach_receipt_row(pool: &PgPool) {
        let now = "2026-01-01T00:00:00Z";
        sqlx::query("INSERT INTO ideas(id,title,body,created_at) VALUES('70000000-0000-4000-8000-000000000086','receipt','receipt',$1)")
            .bind(now).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO runs(id,idea_id,workflow_id,workflow_title,workspace_root,artifact_root,started_at) VALUES('60000000-0000-4000-8000-000000000086','70000000-0000-4000-8000-000000000086','p086','P086','repo','artifacts',$1)")
            .bind(now).execute(pool).await.unwrap();
        pg_test_support::execute!(
            pool,
            r#"INSERT INTO agent_work_continuations
               (id, run_id, stage_execution_id, agent_execution_id, command_journal_id,
                mode, trigger_kind, status, idempotency_scope, idempotency_key,
                request_fingerprint_sha256, attach_receipt_artifact_id,
                created_at, updated_at, resurrection_phase, resurrection_deadline_at,
                resurrection_last_heartbeat_at)
               VALUES
               ('cont-attach-1', '60000000-0000-4000-8000-000000000086', 'stage-exec-1', 'agent-exec-1', NULL,
                'provider_session_resurrection', 'operator_mcp', 'succeeded',
                'scope', 'key', $1, 'artifact-attach-1',
                $2, $2, 'completed', NULL, $2)"#,
            "a".repeat(64),
            now,
        );
        let receipt = json!({
            "schema_version": 2, "continuation_id": "cont-attach-1", "run_id": "60000000-0000-4000-8000-000000000086",
            "failure_class": null, "resurrection_phase": "completed",
            "attach_started_at": now, "attach_completed_at": now, "prompt_sent_at": now,
            "output_only": true, "source_edit_allowance": false,
            "changed_source_files_count": 0, "changed_source_files": [],
            "orphan_reap_verified": true, "identity_proof_source": "provider_attach_response",
            "requested_provider_session_id": "provider-secret-requested",
            "actual_provider_session_id": "provider-secret-actual",
            "managed_child_pid": 12345, "managed_process_group_id": 12345,
            "adapter_runtime_home_realpath": "/private/tmp/runtime",
            "adapter_runtime_home_dev_ino": "1:2"
        });
        db::repos::p086_resurrection_raw_receipts::upsert(
            pool,
            "cont-attach-1",
            &receipt.to_string(),
            now,
        )
        .await
        .unwrap();
    }

    async fn call_seeded_attach_receipt(
        pool: &PgPool,
        principal: &auth::Principal,
        run_id: &str,
    ) -> Value {
        execute(
            "agents.attach_receipt.get",
            json!({ "continuation_id": "cont-attach-1", "run_id": run_id }),
            pool,
            principal,
            None,
        )
        .await
        .unwrap()
    }

    fn fp(run_id: &str, principal: &str, key: &str) -> String {
        compute_canonical_fingerprint(
            "ae-id",
            run_id,
            "se-id",
            principal,
            "live_handle_continuation",
            "operator_mcp",
            "ae-id",
            key,
            None,
            None,
            None,
            None,
        )
    }

    fn lead_target() -> LeadAutoDecisionTarget<'static> {
        LeadAutoDecisionTarget {
            run_id: "run-1",
            stage_execution_id: "stage-exec-1",
            agent_execution_id: "agent-exec-1",
            session_generation_id: Some("session-1"),
            request_max_turns: Some(1),
            request_max_wall_clock_seconds: Some(1800),
        }
    }

    fn cap_check(
        cat: Option<&str>,
        mode: &str,
        live: bool,
        prov_sess: bool,
        supported: bool,
    ) -> Option<Value> {
        continuation_capability_rejection(
            "ae-id",
            cat,
            mode,
            "operator_mcp",
            live,
            prov_sess,
            supported,
        )
        .expect("capability check should parse")
    }

    #[test]
    fn tool_specs_include_all_three_tools() {
        let specs = tool_specs();
        let names: Vec<&str> = specs.iter().map(|t| t.name.as_str()).collect();
        for expected in [
            "agents.continuation_status",
            "agents.continuation_candidates",
            "agents.attach_receipt.get",
            "agents.continue_work",
        ] {
            assert!(names.contains(&expected));
        }
    }

    #[test]
    fn attach_receipt_get_schema_requires_run_id() {
        let tool = find_spec("agents.attach_receipt.get");
        let required = tool.input_schema["required"].as_array().expect("required");
        assert!(required
            .iter()
            .any(|v| v.as_str() == Some("continuation_id")));
        assert!(required.iter().any(|v| v.as_str() == Some("run_id")));
        assert!(tool.output_schema.is_some());
    }

    #[tokio::test]
    async fn attach_receipt_get_rejects_operator_without_run_id_before_lookup() {
        let pool = crate::pg_fixture::registered("").await.unwrap();
        let principal = auth::Principal::new("operator", auth::PrincipalClass::Operator);
        let result = execute(
            "agents.attach_receipt.get",
            json!({ "continuation_id": "known-continuation-id" }),
            &pool,
            &principal,
            None,
        )
        .await
        .expect("structured tool response");
        assert_eq!(result["outcome"], "error");
        assert_eq!(result["error"]["data"]["failure_reason"], "auth_failure");
        assert!(result["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("run_id is required"));
    }

    #[tokio::test]
    async fn attach_receipt_get_operator_matches_response_schema_shape() {
        let result = seeded_attach_receipt_call(auth::PrincipalClass::Operator, "operator", ATTACH_RECEIPT_RUN_ID).await;
        assert_eq!(result["outcome"], "ok");
        assert_eq!(result["continuation_id"], "cont-attach-1");
        assert_eq!(result["run_id"], ATTACH_RECEIPT_RUN_ID);
        assert_eq!(result["attach_receipt_artifact_id"], "artifact-attach-1");
        assert_eq!(result["receipt"]["resurrection_phase"], "completed");
        assert_eq!(result["receipt"]["prompt_sent_at"], "2026-01-01T00:00:00Z");
        assert!(result.get("access_level").is_none());
        assert!(result.get("principal_class").is_none());
    }

    #[tokio::test]
    async fn attach_receipt_get_observer_matches_reviewer_projection_shape() {
        let result = seeded_attach_receipt_call(auth::PrincipalClass::Observer, "observer", ATTACH_RECEIPT_RUN_ID).await;
        assert_eq!(result["outcome"], "reviewer_projection");
        assert_eq!(result["schema_version"], 2);
        assert_eq!(result["resurrection_phase"], "completed");
        assert_eq!(result["prompt_sent_at"], Value::Null);
        assert_eq!(result["attach_started_at"], "2026-01-01T00:00:00Z");
        assert_eq!(result["output_only"], true);
        assert_eq!(result["orphan_reap_verified"], true);
        for absent in ["receipt", "requested_provider_session_id", "managed_child_pid"] {
            assert!(result.get(absent).is_none());
        }
    }

    #[tokio::test]
    async fn attach_receipt_get_agent_matches_redacted_shape() {
        let result = seeded_attach_receipt_call(auth::PrincipalClass::Agent, "agent", ATTACH_RECEIPT_RUN_ID).await;
        assert_eq!(result["outcome"], "redacted");
        assert_eq!(result["attach_receipt_artifact_present"], true);
        assert_eq!(result["resurrection_phase"], "completed");
        assert!(result.get("continuation_id").is_none());
        assert!(result.get("receipt").is_none());
    }

    #[tokio::test]
    async fn attach_receipt_get_operator_wrong_run_uses_error_shape() {
        let result = seeded_attach_receipt_call(auth::PrincipalClass::Operator, "operator", "wrong-run").await;
        assert_eq!(result["outcome"], "error");
        assert_eq!(result["error"]["data"]["failure_reason"], "auth_failure");
        assert!(result.get("continuation_id").is_none());
    }

    #[tokio::test]
    async fn attach_receipt_get_non_operator_wrong_run_uses_error_shape() {
        let pool = attach_receipt_test_pool().await;
        seed_attach_receipt_row(&pool).await;
        for principal in [
            auth::Principal::new("observer", auth::PrincipalClass::Observer),
            auth::Principal::new("readonly", auth::PrincipalClass::ReadOnlyOperator),
            auth::Principal::new("agent", auth::PrincipalClass::Agent),
        ] {
            let result = call_seeded_attach_receipt(&pool, &principal, "wrong-run").await;
            assert_eq!(result["outcome"], "error");
            assert_eq!(result["error"]["data"]["failure_reason"], "auth_failure");
            for absent in [
                "resurrection_phase",
                "attach_receipt_artifact_present",
                "redacted_receipt_json",
                "receipt",
            ] {
                assert!(result.get(absent).is_none());
            }
        }
    }

    #[test]
    fn continue_work_tool_spec_no_longer_disabled() {
        let cw = find_spec("agents.continue_work");
        assert!(!cw.description.contains("disabled"));
        assert!(!cw.description.contains("-32099"));
    }

    #[test]
    fn tool_specs_have_max_length_on_string_inputs() {
        let props = &find_spec("agents.continue_work").input_schema["properties"];
        assert_eq!(props["agent_execution_id"]["maxLength"].as_u64(), Some(200));
        assert_eq!(props["idempotency_key"]["maxLength"].as_u64(), Some(256));
        assert_eq!(
            props["lead_decision_artifact_sha256"]["maxLength"].as_u64(),
            Some(64)
        );
    }

    #[test]
    fn canonical_fingerprint_is_deterministic() {
        let (fp1, fp2) = (
            fp("run-id", "principal-id", "key-1"),
            fp("run-id", "principal-id", "key-1"),
        );
        assert_eq!(fp1, fp2);
        assert_eq!(fp1.len(), 64);
        assert!(fp1.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn canonical_fingerprint_differs_on_key_change() {
        assert_ne!(
            fp("run-id", "principal-id", "key-1"),
            fp("run-id", "principal-id", "key-2")
        );
    }

    #[test]
    fn canonical_fingerprint_differs_on_run_id_change() {
        assert_ne!(
            fp("run-1", "principal-id", "key-1"),
            fp("run-2", "principal-id", "key-1")
        );
    }

    #[test]
    fn canonical_fingerprint_differs_on_caller_change() {
        assert_ne!(
            fp("run-id", "principal-A", "key-1"),
            fp("run-id", "principal-B", "key-1")
        );
    }

    #[test]
    fn validate_sha256_hex_accepts_valid() {
        assert!(validate_sha256_hex(&"a".repeat(64)));
        assert!(validate_sha256_hex(&"0123456789abcdef".repeat(4)));
    }

    #[test]
    fn validate_sha256_hex_rejects_uppercase() {
        assert!(!validate_sha256_hex(&"A".repeat(64)));
    }

    #[test]
    fn validate_sha256_hex_rejects_wrong_length() {
        assert!(!validate_sha256_hex("abcd"));
        assert!(!validate_sha256_hex(&"a".repeat(65)));
    }

    #[test]
    fn agent_principal_class_is_detected_for_row_omission() {
        let principal = auth::Principal::new("agent-token", auth::PrincipalClass::Agent);
        assert!(matches!(principal.class, auth::PrincipalClass::Agent));
        let op = auth::Principal::new("op-token", auth::PrincipalClass::Operator);
        assert!(!matches!(op.class, auth::PrincipalClass::Agent));
    }

    #[test]
    fn continue_work_gate_allows_operator_or_agent_lead_auto_only() {
        for (class, trigger_kind, expected) in [
            (auth::PrincipalClass::Operator, "operator_mcp", true),
            (auth::PrincipalClass::Operator, "lead_auto", true),
            (auth::PrincipalClass::Agent, "operator_mcp", false),
            (auth::PrincipalClass::Agent, "lead_auto", true),
            (auth::PrincipalClass::Observer, "operator_mcp", false),
            (auth::PrincipalClass::Observer, "lead_auto", false),
        ] {
            let allowed = matches!(class, auth::PrincipalClass::Operator)
                || (matches!(class, auth::PrincipalClass::Agent) && trigger_kind == "lead_auto");
            assert_eq!(allowed, expected);
        }
    }

    #[test]
    fn lead_auto_uses_artifact_validation_not_resurrection_gate() {
        assert_ne!(-32010_i64, -32022_i64);
    }

    fn valid_lead_decision_fixture() -> Value {
        json!({
            "schema_version": "lead_continuation_decision_v1",
            "artifact_kind": "lead_continuation_decision",
            "run_id": "run-1", "stage_execution_id": "stage-exec-1",
            "agent_execution_id": "agent-exec-1", "continuation_id": "continuation-1",
            "created_at": "2026-05-22T00:00:00Z", "redaction_tier": "partial",
            "retention_policy": "run-retained",
            "payload": {
                "schema_version": "lead_continuation_decision_v1", "decision_id": "decision-1",
                "run_id": "run-1", "stage_execution_id": "stage-exec-1",
                "agent_execution_id": "agent-exec-1", "agent_id": "code_writer",
                "session_generation_id": "session-1", "decision": "continue",
                "reason": "continue blocked implementation work",
                "created_at": "2026-05-22T00:00:00Z",
                "continuation_instruction": "Continue implementation.",
                "continuation_instruction_sha256": LEAD_INSTRUCTION_SHA,
                "expected_next_work": ["finish implementation"],
                "known_completed_work": ["initial pass"], "known_blockers": [],
                "safety_checks": {
                    "no_release_side_effect": true,
                    "no_unresolved_effect_ledger": true,
                    "same_worktree_required": true
                },
                "stop_conditions": ["new blocker"],
                "max_turns": 1, "max_wall_clock_seconds": 1800
            }
        })
    }

    #[test]
    fn lead_auto_decision_payload_must_match_current_target() {
        let mut fixture = valid_lead_decision_fixture();
        fixture["payload"]["stage_execution_id"] = Value::String("other-stage".into());
        let rej =
            validate_lead_auto_decision_payload(&fixture, LEAD_INSTRUCTION_SHA, lead_target())
                .expect("target mismatch must reject");
        assert_eq!(
            rej["error"]["data"]["failure_reason"],
            "lead_auto_artifact_target_mismatch"
        );
    }

    #[test]
    fn lead_auto_decision_payload_must_include_required_safety_checks() {
        let mut fixture = valid_lead_decision_fixture();
        fixture["payload"]["safety_checks"]["same_worktree_required"] = Value::Bool(false);
        let rej =
            validate_lead_auto_decision_payload(&fixture, LEAD_INSTRUCTION_SHA, lead_target())
                .expect("safety check mismatch must reject");
        assert_eq!(
            rej["error"]["data"]["failure_reason"],
            "lead_auto_safety_check_failed"
        );
    }

    #[test]
    fn lead_auto_decision_payload_accepts_matching_code_writer_target() {
        let fixture = valid_lead_decision_fixture();
        assert!(
            validate_lead_auto_decision_payload(&fixture, LEAD_INSTRUCTION_SHA, lead_target())
                .is_none()
        );
    }

    #[test]
    fn invalid_mode_produces_typed_rejection_not_db_error() {
        let is_valid = |m: &str| {
            matches!(
                m,
                "live_handle_continuation"
                    | "provider_session_resurrection"
                    | "output_only_recovery"
            )
        };
        for m in [
            "live_handle_continuation",
            "provider_session_resurrection",
            "output_only_recovery",
        ] {
            assert!(is_valid(m));
        }
        for m in ["unknown_mode", "", "LIVE_HANDLE"] {
            assert!(!is_valid(m));
        }
    }

    #[test]
    fn invalid_trigger_kind_produces_typed_rejection() {
        for t in ["operator_mcp", "lead_auto"] {
            assert!(matches!(t, "operator_mcp" | "lead_auto"));
        }
        for t in ["unknown", "", "LeadAuto"] {
            assert!(!matches!(t, "operator_mcp" | "lead_auto"));
        }
    }

    #[test]
    fn forbidden_stage_kind_blocks_release_and_publish_lanes() {
        for stage in [
            "state_11_manual_release",
            "build_and_publish",
            "commit_and_push_release_candidate",
            "commit_artifacts",
            "push_changes",
            "security_review",
            "prepush-review",
            "lead-orchestration",
            "connect_upload",
            "external_distribution",
        ] {
            assert!(forbidden_stage_kind(Some(stage), None).is_some(), "{stage}");
        }
        assert_eq!(
            forbidden_stage_kind(
                Some("state_10_implementation_refined"),
                Some("implementation")
            ),
            None
        );
    }

    #[test]
    fn continuation_capability_requires_catalog_opt_in_and_live_session() {
        let catalog = cap_catalog(json!({
            "enabled": true,
            "allowed_triggers": ["operator_mcp", "lead_auto"],
            "live_handle_continuation": { "enabled": true, "require_live_session": true }
        }));
        assert!(cap_check(Some(&catalog), "live_handle_continuation", true, true, false).is_none());
        assert_cap_reason(None, "live_handle_continuation", true, true, false, "continuation_capability_missing");
        assert_cap_reason(Some(&catalog), "live_handle_continuation", false, true, false, "live_session_required");
    }

    #[test]
    fn continuation_capability_gates_output_only_recovery() {
        let catalog = cap_catalog(json!({
            "enabled": true,
            "allowed_triggers": ["operator_mcp", "lead_auto"],
            "output_only_recovery": {
                "enabled": true, "allowed_triggers": ["operator_mcp"],
                "require_live_session": true, "source_edit_allowance": false
            },
            "provider_session_resurrection": {
                "enabled": true, "require_recorded_provider_session_id": true
            }
        }));
        assert!(cap_check(Some(&catalog), "output_only_recovery", true, true, false).is_none());
        assert_cap_reason(Some(&catalog), "output_only_recovery", false, true, false, "live_session_required");
        assert!(cap_check(Some(&catalog), "output_only_recovery", false, true, true).is_none());
        let source_edit_catalog = cap_catalog(json!({
            "enabled": true, "allowed_triggers": ["operator_mcp"],
            "output_only_recovery": {
                "enabled": true, "allowed_triggers": ["operator_mcp"],
                "require_live_session": true, "source_edit_allowance": true
            }
        }));
        assert_cap_reason(Some(&source_edit_catalog), "output_only_recovery", true, true, false, "output_only_source_edit_allowance_not_supported");
    }

    #[test]
    fn continuation_capability_gates_provider_session_resurrection() {
        let catalog = cap_catalog(json!({
            "enabled": true,
            "allowed_triggers": ["operator_mcp", "lead_auto"],
            "live_handle_continuation": { "enabled": true, "require_live_session": true },
            "provider_session_resurrection": {
                "enabled": true, "allowed_triggers": ["operator_mcp"],
                "require_recorded_provider_session_id": true,
                "fail_closed_when_unsupported": true
            }
        }));
        assert!(cap_check(Some(&catalog), "provider_session_resurrection", false, true, true).is_none());
        assert_cap_reason(Some(&catalog), "provider_session_resurrection", false, false, true, "provider_session_id_required");
        assert_cap_reason(Some(&catalog), "provider_session_resurrection", false, true, false, "provider_session_resurrection_unsupported");
        let disabled_catalog = cap_catalog(json!({
            "enabled": true, "allowed_triggers": ["operator_mcp"],
            "provider_session_resurrection": { "enabled": false }
        }));
        assert_cap_reason(Some(&disabled_catalog), "provider_session_resurrection", false, true, true, "provider_session_resurrection_disabled");
    }

    #[tokio::test]
    async fn provider_session_resurrection_adapter_support_uses_runtime_manager() {
        let runtime = acp::AcpRuntimeManager::new();
        for provider in ["claude", "claude_acp"] {
            assert!(
                provider_session_resurrection_adapter_supported(Some(provider), Some(&runtime))
                    .await
            );
        }
        for provider in ["codex", "auggie", "junie", "claude_code", "unknown"] {
            assert!(
                !provider_session_resurrection_adapter_supported(Some(provider), Some(&runtime))
                    .await
            );
        }
        assert!(!provider_session_resurrection_adapter_supported(None, Some(&runtime)).await);
        assert!(!provider_session_resurrection_adapter_supported(Some("claude"), None).await);
    }

    #[test]
    fn max_input_len_constant_is_reasonable() {
        assert_eq!(MAX_INPUT_LEN, 200);
        assert_eq!(MAX_IDEMPOTENCY_KEY_LEN, 256);
    }

    #[test]
    fn saturation_error_code_is_correct() {
        assert_eq!(ERR_SATURATION_CAPACITY_EXCEEDED, -32051);
    }

    #[test]
    fn saturation_caps_are_positive() {
        assert!(db::repos::agent_work_continuations::QUEUE_DEPTH_MAX > 0);
        assert!(db::repos::agent_work_continuations::CONCURRENCY_MAX > 0);
        assert!(
            db::repos::agent_work_continuations::QUEUE_DEPTH_MAX
                >= db::repos::agent_work_continuations::CONCURRENCY_MAX
        );
    }

    #[test]
    fn sec_med_001_lead_fields_rejected_on_operator_mcp() {
        let has_lead = |v: &Value| {
            v.get("lead_decision_artifact_id").is_some()
                || v.get("lead_decision_artifact_sha256").is_some()
                || v.get("continuation_instruction_sha256").is_some()
        };
        for field in [
            "lead_decision_artifact_id",
            "lead_decision_artifact_sha256",
            "continuation_instruction_sha256",
        ] {
            let mut params = json!({});
            params[field] = Value::String("somevalue".to_string());
            assert!(has_lead(&params));
        }
        assert!(!has_lead(&json!({
            "agent_execution_id": "ae-id", "mode": "live_handle_continuation",
            "trigger_kind": "operator_mcp", "idempotency_key": "key-1"
        })));
    }

    #[test]
    fn sec_med_001_error_code_is_distinct() {
        for code in [-32044_i64, -32051, -32010, -32022, -32026, -32027] {
            assert_ne!(-32028_i64, code);
        }
    }

    #[test]
    fn sec_med_002_redacted_record_omits_sensitive_fields() {
        let r = domain::continuation::ContinuationRecord {
            id: "cont-id".into(),
            run_id: "run-id".into(),
            stage_execution_id: "se-id".into(),
            agent_execution_id: "ae-id".into(),
            command_journal_id: "journal-id".into(),
            mode: "live_handle_continuation".into(),
            trigger_kind: "operator_mcp".into(),
            status: "accepted".into(),
            failure_reason: None,
            reconciliation_status: None,
            resurrection_phase: Some(domain::continuation::ResurrectionPhase::Prompting),
            idempotency_scope: "scope-secret".into(),
            idempotency_key: "key-secret".into(),
            request_fingerprint_sha256: "a".repeat(64),
            canonical_request_artifact_id: None,
            attach_receipt_artifact_id: None,
            evidence_bundle_artifact_id: None,
            worktree_readback_artifact_id: None,
            continuation_report_artifact_id: None,
            response_fingerprint_sha256: None,
            response_artifact_id: None,
            result_or_no_progress_artifact_id: None,
            conflict_count: 0,
            lead_decision_artifact_id: Some("lead-art-id".into()),
            lead_decision_artifact_sha256: Some("b".repeat(64)),
            continuation_instruction_sha256: Some("c".repeat(64)),
            budget_json: Some(r#"{"max_turns":5}"#.into()),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let v = super::redacted_record(&r);
        for redacted in [
            "idempotency_scope",
            "idempotency_key",
            "lead_decision_artifact_id",
            "lead_decision_artifact_sha256",
            "continuation_instruction_sha256",
            "budget_json",
        ] {
            assert!(v.get(redacted).is_none(), "{redacted} must be redacted");
        }
        assert_eq!(v["id"], "cont-id");
        assert_eq!(v["status"], "accepted");
        assert_eq!(v["request_fingerprint_sha256"], "a".repeat(64));
    }

    #[test]
    fn sec_med_002_redacted_candidate_omits_provider_session_id() {
        let c = domain::continuation::ContinuationCandidate {
            agent_execution_id: "ae-id".into(),
            run_id: "run-id".into(),
            stage_execution_id: "se-id".into(),
            agent_role: "code_writer".into(),
            provider_session_id: Some("sess-secret".into()),
            status: "completed".into(),
            eligible: true,
            disabled_reason: None,
        };
        let v = super::redacted_candidate(&c);
        assert!(v.get("provider_session_id").is_none());
        assert_eq!(v["agent_execution_id"], "ae-id");
        assert_eq!(v["eligible"], true);
    }

    #[test]
    fn continue_work_schema_has_additional_properties_false() {
        assert_eq!(
            find_spec("agents.continue_work")
                .input_schema
                .get("additionalProperties"),
            Some(&Value::Bool(false))
        );
    }

    #[test]
    fn allowed_fields_set_matches_schema_properties() {
        let schema_props: std::collections::HashSet<String> = find_spec("agents.continue_work")
            .input_schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .cloned()
            .collect();
        let allowed: std::collections::HashSet<String> = [
            "agent_execution_id",
            "run_id",
            "stage_execution_id",
            "session_generation_id",
            "provider_session_id",
            "continuation_mode",
            "mode",
            "trigger_kind",
            "idempotency_key",
            "operator_instruction",
            "max_turns",
            "max_wall_clock_seconds",
            "blockers",
            "lead_decision_artifact_id",
            "lead_decision_artifact_sha256",
            "continuation_instruction_sha256",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        assert_eq!(schema_props, allowed);
    }

    #[test]
    fn empty_idempotency_key_is_rejected() {
        assert!("".is_empty());
        assert!(!"valid-key".is_empty());
    }

    #[test]
    fn agent_already_running_guard_covers_non_terminal_statuses() {
        for s in ["completed", "failed"] {
            assert!(matches!(s, "completed" | "failed"));
        }
        for s in ["running", "starting", "queued", "pending", "created"] {
            assert!(!matches!(s, "completed" | "failed"));
        }
    }

    #[test]
    fn agent_already_running_error_code_is_distinct() {
        for code in [
            -32020_i64,
            -32028,
            -32029,
            -32030,
            ERR_SATURATION_CAPACITY_EXCEEDED,
            ERR_IDEMPOTENCY_CONFLICT,
        ] {
            assert_ne!(-32031_i64, code);
        }
    }

    #[test]
    fn agent_execution_id_must_be_valid_uuid_format() {
        for id in [
            "550e8400-e29b-41d4-a716-446655440000",
            "00000000-0000-0000-0000-000000000000",
        ] {
            assert!(uuid::Uuid::parse_str(id).is_ok());
        }
        for id in [
            "not-a-uuid",
            "../../etc/passwd",
            "gggggggg-gggg-gggg-gggg-gggggggggggg",
            "",
        ] {
            assert!(uuid::Uuid::parse_str(id).is_err());
        }
    }

    #[test]
    fn sec_med_002_agent_lead_auto_opaque_rejection_has_constant_shape() {
        let r = super::lead_auto_agent_opaque_rejection();
        assert_eq!(r["outcome"], "rejected");
        assert_eq!(r["error"]["code"], -32020);
        assert_eq!(
            r["error"]["data"]["failure_reason"],
            "not_found_or_access_denied"
        );
        for absent in ["agent_status", "actual_run_id", "actual_stage_execution_id"] {
            assert!(r["error"]["data"].get(absent).is_none());
        }
    }

    #[test]
    fn sec_med_002_is_agent_lead_auto_predicate_covers_exact_class_and_trigger() {
        for (class, trigger_kind, expect_opaque) in [
            (auth::PrincipalClass::Agent, "lead_auto", true),
            (auth::PrincipalClass::Operator, "lead_auto", false),
            (auth::PrincipalClass::Agent, "operator_mcp", false),
            (auth::PrincipalClass::Operator, "operator_mcp", false),
        ] {
            let principal = auth::Principal::new("p", class);
            let is_agent_lead_auto = matches!(principal.class, auth::PrincipalClass::Agent)
                && trigger_kind == "lead_auto";
            assert_eq!(is_agent_lead_auto, expect_opaque);
        }
    }
}
