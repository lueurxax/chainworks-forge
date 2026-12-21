use anyhow::Result;
use serde_json::{json, Value};
use sqlx::PgPool;

use db::repos::{approvals, lead_mediation_confirmations};
use domain::commands::{
    ApprovalResolutionDecision, Command, ResolveApprovalCmd, ResolveLeadMediationConfirmationCmd,
};
use domain::ids::{ApprovalId, RunId};
use domain::mediation::{ApprovalInboxItem, ApprovalSubjectKind};
use engine::command_handler::{validate_caller_request_id, CommandHandler};

use super::{
    p083_caller_request_id_prop_with_desc, p083_lifecycle_output_schema_inner,
    p083_lifecycle_success_value, req_str, req_string, tool_spec, tool_spec_with_output,
};
use crate::protocol::McpTool;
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

fn p083_lifecycle_output_schema() -> Value {
    p083_lifecycle_output_schema_inner(false)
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
            "Resolve a pending approval or mediation confirmation. Requires a \
             CallerRequestId (lowercase UUIDv4) for command_idempotency_contract_v1 \
             replay safety (TTL=300s).",
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "required": ["approval_id", "resolution", "caller_request_id"],
                "additionalProperties": false,
                "properties": {
                    "subject_kind": {
                        "type": "string",
                        "enum": ["stage_approval", "lead_mediation_confirmation"],
                        "description": "Type of approval subject. Omit or use 'stage_approval' for legacy stage approval compatibility."
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "P072: Canonical approval identifier for stage approvals. Preferred over run_id+stage_id."
                    },
                    "subject_id": {
                        "type": "string",
                        "description": "Subject identifier (confirmation id for mediation)"
                    },
                    "run_id": { "type": "string", "description": "Deprecated compatibility hint for stage_approval; required for lead_mediation_confirmation" },
                    "stage_id": { "type": "string", "description": "Deprecated compatibility hint for stage_approval" },
                    "resolution": {
                        "type": "string",
                        "enum": ["approve", "reject"],
                        "description": "P083 approval resolution"
                    },
                    "comment": { "type": "string" },
                    "conflict_fingerprint": {
                        "type": "string",
                        "description": "Required for lead_mediation_confirmation"
                    },
                    "caller_request_id": p083_caller_request_id_prop_with_desc("CallerRequestId: lowercase UUIDv4 for command_idempotency_contract_v1 (TTL=300s)")
                }
            }),
            p083_lifecycle_output_schema(),
        ),
    ]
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
            Ok(serde_json::to_value(&inbox)?)
        }
        "approvals.resolve" => match params["subject_kind"].as_str().unwrap_or("stage_approval") {
            "lead_mediation_confirmation" => {
                resolve_mediation_confirmation(&params, cmd_handler, principal).await
            }
            "stage_approval" => resolve_stage_approval(&params, cmd_handler, principal).await,
            unknown => anyhow::bail!(
                "Unknown subject_kind: '{unknown}'. Expected 'stage_approval' or 'lead_mediation_confirmation'"
            ),
        },
        _ => Err(anyhow::anyhow!("Unknown tool: {tool_name}")),
    }
}

async fn resolve_stage_approval(
    params: &Value,
    cmd_handler: &CommandHandler,
    principal: &auth::Principal,
) -> Result<Value> {
    let decision_str = req_str(params, "resolution")?;
    let comment = params["comment"].as_str().map(str::to_string);
    let Some(rid) = params["caller_request_id"].as_str() else {
        anyhow::bail!(
            "approvals.resolve requires 'caller_request_id' (lowercase UUIDv4 per P083 command_idempotency_contract_v1)"
        );
    };
    validate_caller_request_id(rid)?;
    let p083_request_id = rid.to_string();
    let p081_idempotency_key: Option<String> = None;
    let caller =
        mcp_caller(principal, "approvals.resolve").with_request_id(p083_request_id.clone());

    if let Some(approval_id_str) = params["approval_id"].as_str() {
        let approval_id: ApprovalId = approval_id_str
            .parse::<uuid::Uuid>()
            .map_err(|e| anyhow::anyhow!("Invalid approval_id: {e}"))?
            .into();
        let decision = parse_p083_approval_resolution(decision_str)?;
        // Server-resolve run_id and stage_id from the approval record.
        let approval = db::repos::command_journal::approval(cmd_handler.pool(), approval_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Approval '{approval_id}' not found"))?;
        if params["run_id"]
            .as_str()
            .is_some_and(|h| h != approval.run_id.to_string())
        {
            anyhow::bail!("Compatibility hint run_id does not match resolved provenance");
        }
        if params["stage_id"]
            .as_str()
            .is_some_and(|h| h != approval.stage_id)
        {
            anyhow::bail!("Compatibility hint stage_id does not match resolved provenance");
        }
        let cmd = Command::ResolveApproval(ResolveApprovalCmd {
            approval_id,
            decision,
            rationale: comment,
            run_id: approval.run_id,
            stage_id: approval.stage_id,
            idempotency_key: p081_idempotency_key,
            request_id: Some(p083_request_id.clone()),
        });

        let _commanded = cmd_handler.handle(cmd, caller).await?;
        return Ok(p083_lifecycle_success_value(
            &p083_request_id,
            &p083_request_id,
        ));
    }

    // Legacy path: resolve by run_id + stage_id.
    let run_id: RunId = params["run_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Missing 'run_id' (required when approval_id is absent)"))?
        .parse()?;
    let stage_id = params["stage_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Missing 'stage_id' (required when approval_id is absent)"))?
        .to_string();

    let decision = parse_p083_approval_resolution(decision_str)?;

    let approval = db::repos::command_journal::approval_for_request(
        cmd_handler.pool(),
        &principal.id,
        &p083_request_id,
        run_id,
        &stage_id,
    )
    .await?
    .ok_or_else(|| {
        anyhow::anyhow!(
            "No pending approval found for run '{}', stage '{}'",
            run_id,
            stage_id
        )
    })?;

    let cmd = Command::ResolveApproval(ResolveApprovalCmd {
        approval_id: approval.id,
        decision,
        rationale: comment,
        run_id: approval.run_id,
        stage_id: approval.stage_id,
        idempotency_key: None,
        request_id: Some(p083_request_id.clone()),
    });
    cmd_handler.handle(cmd, caller).await?;
    Ok(p083_lifecycle_success_value(
        &p083_request_id,
        &p083_request_id,
    ))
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

    let confirmation = lead_mediation_confirmations::find_by_id(cmd_handler.pool(), &subject_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Mediation confirmation '{subject_id}' not found"))?;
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
