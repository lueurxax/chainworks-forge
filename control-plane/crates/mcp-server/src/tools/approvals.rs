use anyhow::{ensure, Result};
use serde_json::{json, Value};
use sqlx::PgPool;

use db::repos::{
    approvals, human_presentations::approvals as presentation, lead_mediation_confirmations,
    review_source_access::AccessError,
};
use domain::commands::{
    ApprovalResolutionDecision, Command, ResolveApprovalCmd, ResolveLeadMediationConfirmationCmd,
};
use domain::human_presentations::{PresentationContract, PresentationError};
use domain::ids::{ApprovalId, RunId};
use domain::mediation::{ApprovalInboxItem, ApprovalSubjectKind};
use engine::command_handler::{validate_caller_request_id, CommandHandler};

use super::{
    p083_caller_request_id_prop_with_desc, p083_lifecycle_output_schema_inner,
    p083_lifecycle_success_value, req_str, req_string, tool_spec, tool_spec_with_output,
};
use crate::protocol::{JsonRpcResponse, McpTool};
use crate::request_context::mcp_caller;

fn validate_uuidv7_idempotency_key(key: &str) -> Result<()> {
    if key.len() != 36 {
        anyhow::bail!("idempotency_key must be a 36-character UUIDv7 string");
    }
    let bytes = key.as_bytes();
    for pos in [8usize, 13, 18, 23] {
        if bytes[pos] != b'-' {
            anyhow::bail!("idempotency_key must be UUIDv7 (hyphen expected at position {pos})");
        }
    }
    if bytes[14] != b'7' {
        anyhow::bail!(
            "idempotency_key must be UUIDv7 (version nibble at position 14 must be '7', got '{}')",
            bytes[14] as char
        );
    }
    if !matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B') {
        anyhow::bail!(
            "idempotency_key must be UUIDv7 (variant nibble at position 19 must be 8/9/a/b, got '{}')",
            bytes[19] as char
        );
    }
    for (i, &b) in bytes.iter().enumerate() {
        if !matches!(i, 8 | 13 | 18 | 23) && !b.is_ascii_hexdigit() {
            anyhow::bail!(
                "idempotency_key must be UUIDv7 (non-hex character '{}' at position {i})",
                b as char
            );
        }
    }
    Ok(())
}

/// A stage approval answers with the lifecycle receipt. A mediation answers
/// with its own result, and the two shapes never mix.
fn resolve_output_schema() -> Value {
    let mut lifecycle = p083_lifecycle_output_schema_inner(false);
    let dialect = lifecycle.as_object_mut().and_then(|schema| schema.remove("$schema"));
    json!({
        "$schema": dialect,
        // MCP clients reject the whole tool list without an object root.
        "type": "object",
        "anyOf": [
            lifecycle,
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["resolved", "journal_id"],
                "properties": { "resolved": { "const": true }, "journal_id": { "type": "string" } }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["result", "resolved", "subject_id", "reason", "journal_id"],
                "properties": {
                    "result": { "const": "stale_or_terminal" },
                    "resolved": { "const": false },
                    "subject_id": { "type": "string" },
                    "reason": { "type": "string" },
                    "journal_id": { "type": "string" }
                }
            }
        ]
    })
}

fn resolve_input_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "if": {
            "required": ["subject_kind"],
            "properties": { "subject_kind": { "const": "lead_mediation_confirmation" } }
        },
        "then": {
            "required": ["run_id", "subject_id", "decision", "conflict_fingerprint", "idempotency_key"],
            "properties": {
                "approval_id": false, "stage_id": false, "resolution": false, "caller_request_id": false,
                "request_version": false, "bundle_sha256": false, "reason": false
            }
        },
        "else": {
            "required": ["resolution", "caller_request_id"],
            "anyOf": [{ "required": ["approval_id"] }, { "required": ["run_id", "stage_id"] }],
            "not": { "required": ["comment", "reason"] },
            "properties": {
                "decision": false, "subject_id": false, "conflict_fingerprint": false, "idempotency_key": false
            }
        },
        "properties": {
            "subject_kind": {
                "type": "string",
                "enum": ["stage_approval", "lead_mediation_confirmation"],
                "description": "Omit or use 'stage_approval' for any stage approval."
            },
            "approval_id": {
                "type": "string", "minLength": 1, "maxLength": 128,
                "description": "P072: Canonical approval identifier for stage approvals. Preferred over run_id+stage_id."
            },
            "subject_id": {
                "type": "string", "minLength": 1,
                "description": "Subject identifier (confirmation id for mediation)"
            },
            "run_id": {
                "type": "string", "minLength": 1,
                "description": "Required for mediation and for stage approval routing without approval_id. Otherwise an optional provenance hint."
            },
            "stage_id": {
                "type": "string", "minLength": 1,
                "description": "Required for stage approval routing without approval_id. Otherwise an optional provenance hint."
            },
            "resolution": {
                "type": "string", "enum": ["approve", "reject"], "description": "P083 approval resolution"
            },
            "request_version": {
                "type": "integer", "minimum": 1, "maximum": i64::MAX,
                "description": "P116: the presentation version that was opened and verified. Required when presentation_contract is immutable_v1."
            },
            "bundle_sha256": {
                "type": "string", "pattern": "^[0-9a-f]{64}$",
                "description": "P116: SHA-256 of the exact manifest bytes of that version."
            },
            "comment": { "type": "string", "description": "Complete rationale of the decision." },
            "reason": {
                "type": "string", "maxLength": MAX_REASON_CHARS,
                "description": "Stage approval alias of comment. Supply only one of them."
            },
            "decision": {
                "type": "string", "enum": ["confirm", "manual_fallback"],
                "description": "Decision for a lead mediation confirmation."
            },
            "conflict_fingerprint": {
                "type": "string", "maxLength": 512, "description": "Required for lead_mediation_confirmation"
            },
            "idempotency_key": {
                "type": "string",
                "pattern": "^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-7[0-9a-fA-F]{3}-[89aAbB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}$",
                "description": "UUIDv7 required for a lead mediation confirmation."
            },
            "caller_request_id": p083_caller_request_id_prop_with_desc("CallerRequestId: lowercase UUIDv4 for command_idempotency_contract_v1 (TTL=300s)")
        }
    })
}

const MAX_REASON_CHARS: usize = 2048;
const MEDIATION: &str = "lead_mediation_confirmation";
const STAGE_FIELDS: &[&str] = &[
    "subject_kind", "approval_id", "run_id", "stage_id", "resolution", "caller_request_id",
    "comment", "reason", "request_version", "bundle_sha256",
];
const MEDIATION_FIELDS: &[&str] = &[
    "subject_kind", "run_id", "subject_id", "decision", "conflict_fingerprint",
    "idempotency_key", "comment",
];

#[derive(Debug)]
struct InvalidParams;

impl std::fmt::Display for InvalidParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid approval parameters")
    }
}

impl std::error::Error for InvalidParams {}

/// A field that would be ignored could be the one the caller relies on.
fn validate_fields(params: &Value) -> Result<()> {
    let fields = params.as_object().ok_or(InvalidParams)?;
    // The frozen plan selects the contract, never the caller.
    ensure!(!fields.contains_key("presentation_contract"), PresentationError::ContractMismatch);
    let allowed =
        if params["subject_kind"] == MEDIATION { MEDIATION_FIELDS } else { STAGE_FIELDS };
    ensure!(!(fields.contains_key("comment") && fields.contains_key("reason")), InvalidParams);
    for (name, value) in fields {
        ensure!(allowed.contains(&name.as_str()), InvalidParams);
        // What a malformed version or digest means depends on the contract of
        // the gate, so it is decided after the gate is known.
        if matches!(name.as_str(), "request_version" | "bundle_sha256") {
            continue;
        }
        let text = value.as_str().ok_or(InvalidParams)?;
        let length = text.chars().count();
        ensure!(
            match name.as_str() {
                "reason" => length <= MAX_REASON_CHARS,
                "approval_id" => (1..=128).contains(&length),
                "run_id" | "stage_id" | "subject_id" => length > 0,
                _ => true,
            },
            InvalidParams
        );
    }
    Ok(())
}

/// Only these fixed texts leave the server. Every other error stays INTERNAL.
pub(crate) fn presentation_error_response(
    id: Option<Value>,
    error: &anyhow::Error,
    request_id: Option<&str>,
) -> Option<JsonRpcResponse> {
    use PresentationError as P;
    let (status, code, message) = if error.is::<InvalidParams>() {
        (-32602, "APPROVAL_INVALID_PARAMS", "Invalid approval parameters.")
    } else {
        match error.downcast_ref::<P>()? {
            P::ContextRequired => (-32602, "PRESENTATION_CONTEXT_REQUIRED",
                "Upgrade your client, then open and verify the current presentation before retrying."),
            P::VersionConflict => (-32009, "APPROVAL_VERSION_CONFLICT",
                "The approval presentation has changed. Open and verify the current presentation."),
            P::ContractMismatch => (-32602, "APPROVAL_CONTRACT_MISMATCH",
                "The presentation context does not match the approval's frozen contract."),
            P::IdempotencyConflict => (-32009, "IDEMPOTENCY_CONFLICT",
                "This caller request ID already belongs to a different approval decision."),
            P::NotActionable => (-32009, "APPROVAL_NOT_ACTIONABLE",
                "This approval already has a decision. Read its saved history."),
            P::Preparing => (-32009, "PRESENTATION_PREPARING",
                "The presentation is still being prepared. Retry when it is ready."),
            P::NotFound => (-32002, "PRESENTATION_NOT_FOUND",
                "The presentation is not available in this scope."),
            P::Unavailable => (-32603, "PRESENTATION_UNAVAILABLE",
                "The saved presentation is missing or failed integrity verification."),
            P::UnsupportedContract | P::InvalidManifest => return None,
        }
    };
    let data = json!({ "code": code, "request_id": request_id });
    Some(JsonRpcResponse::error_with_data(id, status, message, data))
}

pub fn tool_specs() -> Vec<McpTool> {
    vec![
        tool_spec(
            "approvals.list",
            "List pending approvals (mixed inbox: stage approvals + mediation confirmations)",
            json!({ "type": "object", "properties": {} }),
        ),
        tool_spec_with_output(
            "approvals.resolve",
            "Resolve a stage approval by approval_id or by run_id and stage_id, or a lead \
             mediation confirmation by subject_id. An approval whose presentation_contract is \
             immutable_v1 also needs the request_version and bundle_sha256 of the material \
             that was opened and verified.",
            resolve_input_schema(),
            resolve_output_schema(),
        ),
    ]
}

/// What the caller may decide on, added to one pending stage approval. False
/// when a source of its saved version is denied to them.
async fn describe_presentation(
    pool: &PgPool,
    run: RunId,
    principal: &str,
    row: &mut Value,
) -> Result<bool> {
    let approval = row["subject_id"].as_str().unwrap_or_default().to_owned();
    match presentation::contract(pool, &approval).await {
        Ok(PresentationContract::Legacy) => {
            row["presentation_contract"] = "legacy".into();
            return Ok(true);
        }
        Ok(PresentationContract::ImmutableV1) => row["presentation_contract"] = "immutable_v1".into(),
        // One plan this server cannot honour must not hide the other gates.
        Err(error) if error.is::<PresentationError>() => {
            row["presentation_contract"] = "unsupported".into();
            row["presentation_state"] = "unavailable".into();
            row["readback_ref"] = Value::Null;
            return Ok(true);
        }
        Err(error) => return Err(error),
    }
    // The pinned proposal is only one source of the material, so the row links
    // to the saved manifest or to nothing.
    row["readback_ref"] = Value::Null;
    let Some(mut context) = presentation::readback(pool, &approval).await? else {
        row["presentation_state"] = "preparing".into();
        return Ok(true);
    };
    if let Some(version) = context.version_id.as_deref() {
        match presentation::admit_metadata_release(pool, run, version, principal).await {
            Ok(()) => {}
            Err(error) if error.is::<PresentationError>() => return Ok(false),
            Err(error) => return Err(error),
        }
        if context.state == "ready" {
            row["readback_ref"] = format!("run://{run}/human-files/{version}/manifest").into();
        }
    }
    if context.state != "ready" {
        context.version_id = None;
        context.bundle_sha256 = None;
    }
    row["request_version"] = context.request_version.into();
    row["bundle_sha256"] = json!(context.bundle_sha256);
    row["human_file_version_id"] = json!(context.version_id);
    row["presentation_state"] = context.state.into();
    Ok(true)
}

pub async fn execute(
    tool_name: &str,
    params: Value,
    pool: &PgPool,
    cmd_handler: &CommandHandler,
    principal: &auth::Principal,
) -> Result<Value> {
    match tool_name {
        "approvals.list" => {
            let stage_items = approvals::list_pending(pool).await?;
            let mediation_items = lead_mediation_confirmations::list_pending(pool).await?;
            let presented: std::collections::HashMap<String, i64> = sqlx::query_as(
                "SELECT v.approval_id,v.generation FROM workflow_approval_versions v
                 JOIN approvals a ON a.id=v.approval_id WHERE a.decision IN ('pending','requested')",
            )
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
            let mut inbox: Vec<ApprovalInboxItem> = stage_items
                .iter()
                .map(|a| ApprovalInboxItem {
                    subject_kind: ApprovalSubjectKind::StageApproval,
                    subject_id: a.id.to_string(),
                    run_id: a.run_id.to_string(),
                    status: a.decision.to_string(),
                    requested_at: a.requested_at.to_rfc3339(),
                    deadline_at: a.expires_at.map(|t| t.to_rfc3339()),
                    readback_ref: presented.get(&a.id.to_string()).map(|generation| {
                        format!(
                            "chainworks://runs/{}/workflow-outputs/{generation}/proposal_current",
                            a.run_id
                        )
                    }),
                    stage_id: Some(a.stage_id.clone()),
                    decision: Some(a.decision.to_string()),
                    conflict_id: None,
                    conflict_fingerprint: None,
                    suggested_action: None,
                    resolution_mode: None,
                })
                .collect();

            for c in &mediation_items {
                let resolution_mode = db::repos::lead_conflict_mediations::find_by_id(
                    pool,
                    &c.mediation_record_id,
                )
                .await?
                .and_then(|m| domain::mediation::derive_resolution_mode(&m));
                inbox.push(ApprovalInboxItem {
                    subject_kind: ApprovalSubjectKind::LeadMediationConfirmation,
                    subject_id: c.id.clone(),
                    run_id: c.run_id.clone(),
                    status: c.status.to_string(),
                    requested_at: c.requested_at.to_rfc3339(),
                    deadline_at: c.deadline_at.map(|t| t.to_rfc3339()),
                    readback_ref: c.readback_ref.clone(),
                    stage_id: None,
                    decision: None,
                    conflict_id: Some(c.conflict_id.clone()),
                    conflict_fingerprint: Some(c.conflict_fingerprint.clone()),
                    suggested_action: c.suggested_action.clone(),
                    resolution_mode,
                });
            }
            inbox.sort_by(|a, b| a.requested_at.cmp(&b.requested_at));
            let mut visible = Vec::new();
            for item in inbox {
                let run: RunId = item.run_id.parse()?;
                if auth::review_context::require_run(principal, run).is_err() {
                    continue;
                }
                let mut row = serde_json::to_value(&item)?;
                if item.subject_kind != ApprovalSubjectKind::StageApproval
                    || describe_presentation(pool, run, &principal.id, &mut row).await?
                {
                    visible.push(row);
                }
            }
            Ok(Value::Array(visible))
        }
        "approvals.resolve" => {
            validate_fields(&params)?;
            match params["subject_kind"].as_str().unwrap_or("stage_approval") {
                MEDIATION => resolve_mediation_confirmation(&params, cmd_handler, principal).await,
                "stage_approval" => resolve_stage_approval(&params, cmd_handler, principal).await,
                unknown => anyhow::bail!(
                    "Unknown subject_kind: '{unknown}'. Expected 'stage_approval' or 'lead_mediation_confirmation'"
                ),
            }
        }
        _ => Err(anyhow::anyhow!("Unknown tool: {tool_name}")),
    }
}

async fn resolve_stage_approval(
    params: &Value,
    cmd_handler: &CommandHandler,
    principal: &auth::Principal,
) -> Result<Value> {
    let decision = parse_p083_approval_resolution(req_str(params, "resolution")?)?;
    let comment = params["comment"].as_str().or_else(|| params["reason"].as_str());
    let Some(rid) = params["caller_request_id"].as_str() else {
        anyhow::bail!(
            "approvals.resolve requires 'caller_request_id' (lowercase UUIDv4 per P083 command_idempotency_contract_v1)"
        );
    };
    validate_caller_request_id(rid)?;
    let pool = cmd_handler.pool();

    let approval = if let Some(approval_id) = params["approval_id"].as_str() {
        let approval_id: ApprovalId = approval_id
            .parse::<uuid::Uuid>()
            .map_err(|e| anyhow::anyhow!("Invalid approval_id: {e}"))?
            .into();
        // Server-resolve run_id and stage_id from the approval record.
        let approval = db::repos::command_journal::approval(pool, approval_id)
            .await?
            .filter(|a| auth::review_context::require_run(principal, a.run_id).is_ok())
            .ok_or_else(|| anyhow::anyhow!("Approval '{approval_id}' not found"))?;
        if params["run_id"].as_str().is_some_and(|h| h != approval.run_id.to_string()) {
            anyhow::bail!("Compatibility hint run_id does not match resolved provenance");
        }
        if params["stage_id"].as_str().is_some_and(|h| h != approval.stage_id) {
            anyhow::bail!("Compatibility hint stage_id does not match resolved provenance");
        }
        approval
    } else {
        // Legacy path: resolve by run_id + stage_id.
        let run_id: RunId = params["run_id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing 'run_id' (required when approval_id is absent)"))?
            .parse()?;
        let stage_id = params["stage_id"].as_str().ok_or_else(|| {
            anyhow::anyhow!("Missing 'stage_id' (required when approval_id is absent)")
        })?;
        auth::review_context::require_run(principal, run_id).map_err(anyhow::Error::msg)?;
        let found = match presentation::resolve_compat(pool, run_id, stage_id, &principal.id, rid).await {
            // The key settled another gate. Settlement of this one refuses it,
            // and knows what the caller may learn about the other gate.
            Err(error) if error.to_string().starts_with("REQUEST_INTENT_MISMATCH") => {
                approvals::find_pending_by_run_stage(pool, run_id, stage_id).await?
            }
            found => found?,
        };
        found.ok_or_else(|| {
            anyhow::anyhow!("No pending approval found for run '{run_id}', stage '{stage_id}'")
        })?
    };

    // An omitted value and one that cannot be read are different mistakes on a
    // legacy gate: the first is correct there, the second is not.
    let request_version = params.get("request_version").map(|v| v.as_i64().filter(|v| *v >= 1));
    let bundle_sha256 = params.get("bundle_sha256").map(Value::as_str);
    if request_version == Some(None) || bundle_sha256 == Some(None) {
        return Err(match presentation::contract(pool, &approval.id.to_string()).await? {
            PresentationContract::Legacy => PresentationError::ContractMismatch,
            PresentationContract::ImmutableV1 => PresentationError::ContextRequired,
        }
        .into());
    }

    let cmd = ResolveApprovalCmd {
        approval_id: approval.id,
        decision,
        rationale: comment.map(str::to_owned),
        run_id: approval.run_id,
        stage_id: approval.stage_id,
        idempotency_key: None,
        request_id: Some(rid.to_owned()),
        request_version: request_version.flatten(),
        bundle_sha256: bundle_sha256.flatten().map(str::to_owned),
    };
    let caller = mcp_caller(principal, "approvals.resolve").with_request_id(rid);
    cmd_handler.handle_approval_resolution(cmd, caller, principal).await?;
    Ok(p083_lifecycle_success_value(rid, rid))
}

fn parse_p083_approval_resolution(value: &str) -> Result<ApprovalResolutionDecision> {
    match value {
        "approve" => Ok(ApprovalResolutionDecision::Approved),
        "reject" => Ok(ApprovalResolutionDecision::Rejected),
        other => anyhow::bail!(
            "invalid approvals.resolve resolution '{other}'; expected approve or reject"
        ),
    }
}

async fn resolve_mediation_confirmation(
    params: &Value,
    cmd_handler: &CommandHandler,
    principal: &auth::Principal,
) -> Result<Value> {
    let run_id: RunId = req_str(params, "run_id")?.parse()?;
    let subject_id = req_string(params, "subject_id")?;
    let decision_str = req_str(params, "decision")?;
    let conflict_fingerprint = req_string(params, "conflict_fingerprint")?;
    let idempotency_key = req_string(params, "idempotency_key")?;
    let comment = params["comment"].as_str().map(str::to_string);

    if conflict_fingerprint.len() > 512 {
        anyhow::bail!("conflict_fingerprint exceeds maximum length (512 bytes)");
    }
    if conflict_fingerprint
        .bytes()
        .any(|b| b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t'))
    {
        anyhow::bail!("conflict_fingerprint contains invalid control characters");
    }
    validate_uuidv7_idempotency_key(&idempotency_key)?;
    let decision: domain::mediation::MediationConfirmationDecision = decision_str
        .parse()
        .map_err(|e: String| anyhow::anyhow!("{e}"))?;

    auth::review_context::require_run(principal, run_id).map_err(|_| AccessError::NotFound)?;
    let confirmation = lead_mediation_confirmations::find_by_id(cmd_handler.pool(), &subject_id)
        .await?
        .filter(|c| c.run_id == run_id.to_string())
        .ok_or(AccessError::NotFound)?;
    let cmd = Command::ResolveLeadMediationConfirmation(ResolveLeadMediationConfirmationCmd {
        run_id,
        mediation_record_id: confirmation.mediation_record_id,
        confirmation_subject_id: subject_id,
        decision,
        comment,
        conflict_fingerprint,
        idempotency_key,
    });
    let commanded = cmd_handler
        .handle(cmd, mcp_caller(principal, "approvals.resolve"))
        .await?;
    match &commanded.result {
        engine::command_handler::CommandResult::LeadMediationConfirmationStaleOrTerminal {
            confirmation_subject_id,
            reason,
            journal_id,
        } => Ok(json!({
            "result": "stale_or_terminal",
            "resolved": false,
            "subject_id": confirmation_subject_id,
            "reason": reason,
            "journal_id": journal_id,
        })),
        _ => Ok(json!({ "resolved": true, "journal_id": commanded.journal_id })),
    }
}
